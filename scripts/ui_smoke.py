#!/usr/bin/env python3
"""使用本地模拟模型和真实 PTY 检查全屏交互；不访问外部模型。"""
import argparse
import fcntl
import http.server
import json
import os
from pathlib import Path
import pty
import re
import select
import signal
import struct
import subprocess
import tempfile
import termios
import threading
import time


class Model(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.server.requests.append(body)
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        messages = body["messages"]
        user = next(m["content"] for m in reversed(messages) if m["role"] == "user")
        if user == "after switch":
            assert any(
                m["role"] == "user" and m["content"] in ("cancel slow request", "cancel partial request")
                for m in messages
            ), "cancelled turn's user message should remain in context"
        if user == "after slow cancel":
            assert any(
                m["role"] == "user" and m["content"] == "cancel slow request"
                for m in messages
            ), "waiting cancellation must retain the user message"
            assert not any(
                m["role"] == "assistant" and m.get("content") == "never returned"
                for m in messages
            )
        if user == "after partial cancel":
            assert any(
                m["role"] == "user" and m["content"] == "cancel partial request"
                for m in messages
            ), "stream cancellation must retain the user message"
            assert not any(
                m["role"] == "assistant" and m.get("content") == "partial response"
                for m in messages
            ), "aborted assistant message must be projected out"
        if user in ("cancel slow request", "cancel partial request"):
            if user == "cancel partial request":
                chunk = json.dumps({"choices": [{"index": 0, "delta": {"content": "partial response"}}]})
                self.wfile.write(f"data: {chunk}\n\n".encode())
                self.wfile.flush()
            self.server.slow_started.set()
            self.server.release.wait(15)
            return
        if messages[-1]["role"] != "tool":
            choice = {"index": 0, "delta": {"tool_calls": [{"index": 0, "id": "smoke-1", "type": "function", "function": {"name": "read", "arguments": json.dumps({"path": "README.md"})}}]}, "finish_reason": "tool_calls"}
        else:
            assert messages[-1]["content"] == "sandbox fixture"
            choice = {"index": 0, "delta": {"content": "## UI smoke\n\n你好，界面已就绪。"}, "finish_reason": "stop"}
        try:
            # 每次响应 7 个 token：顶栏的累计数只在一轮结束时更新，可以拿来判断本轮已结束。
            usage = {"prompt_tokens": 5, "completion_tokens": 2, "total_tokens": 7}
            event = json.dumps({"choices": [choice], "usage": usage}, ensure_ascii=False)
            self.wfile.write(f"data: {event}\n\ndata: [DONE]\n\n".encode())
            self.wfile.flush()
        except (BrokenPipeError, ConnectionResetError):
            pass


def resize(fd, width, height):
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", height, width, 0, 0))


def startup_errors(binary, env, workspace):
    # 工具选择写错时在进入全屏前报错退出，不需要终端。
    base = [str(binary), "--base-url", "http://127.0.0.1:1/v1", "--model", "m",
            "--api-key", "k", "--workspace", workspace]

    def fails(extra, needle, home=None):
        # 强制打开回溯：报错里仍然不应出现栈回溯。
        run_env = dict(env, AHX_HOME=home or env["AHX_HOME"], RUST_BACKTRACE="1", RUST_LIB_BACKTRACE="1")
        result = subprocess.run(base + extra, env=run_env, stdin=subprocess.DEVNULL,
                                capture_output=True, text=True, timeout=10)
        assert result.returncode == 1 and needle in result.stderr, (extra, result.stderr)
        assert "backtrace" not in result.stderr.lower(), (extra, result.stderr)

    fails(["--tools", "nope"], "--tools：未知工具 'nope'")
    fails(["--exclude-tools", "nope"], "--exclude-tools：未知工具 'nope'")
    fails(["--tools", "read,+write"], "混用")
    fails(["--tools", "+wr*"], "+wr*")
    # 剔除没有增删语义：带 + / - 的条目报错，不能静默地什么也没剔掉。
    for entry in ("-write", "+write", "-wr*"):
        fails([f"--exclude-tools={entry}", "--allow-write"], f"不能带 + / - 前缀：{entry}")
    fails(["--exclude-tools", "-write"], "不能带 + / - 前缀：-write")
    with tempfile.TemporaryDirectory(prefix="ahx-home-") as home:
        Path(home, "settings.toml").write_text('default_tools = ["nope"]\n')
        fails([], "default_tools：未知工具 'nope'", home)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/debug/ahx"))
    parser.add_argument("--log", type=Path)
    args = parser.parse_args()
    binary = args.binary.resolve()
    if not binary.is_file():
        parser.error(f"先构建程序：cargo build -p ahx；找不到 {binary}")
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Model)
    server.daemon_threads = True
    server.requests = []
    server.slow_started = threading.Event()
    server.release = threading.Event()
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    output = bytearray()
    master, slave = pty.openpty()
    resize(slave, 120, 36)
    process = None

    def read_until(predicate, label, timeout=8):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if predicate(bytes(output)):
                return
            if select.select([master], [], [], min(0.1, max(0, deadline - time.monotonic())))[0]:
                try:
                    chunk = os.read(master, 65536)
                except OSError:
                    break
                if not chunk:
                    break
                output.extend(chunk)
        raise AssertionError(f"等待 {label} 超时；程序状态 {process.poll()}")

    def expect(text, start=0):
        # 差分重绘会在宽字符之间插入 CSI；只对文本断言移除控制序列。
        read_until(lambda data: text.encode() in re.sub(rb"\x1b\[[0-?]*[ -/]*[@-~]", b"", data[start:]), text)

    def send(data):
        os.write(master, data)

    tokens = [0]

    def turn(message):
        # 模拟服务每轮收到两次请求（工具调用与结果），共 14 个 token。
        # 顶栏出现新的累计数即本轮结束，之后的按键不会撞上“请求进行中”。
        before = len(server.requests)
        mark = len(output)
        send(message)
        read_until(lambda _: len(server.requests) >= before + 2,
                   f"本轮请求 ({before} -> {len(server.requests)})")
        tokens[0] += 14
        expect(str(tokens[0]), mark)
        return [request["model"] for request in server.requests[before:]]

    def setup_terminal():
        os.setsid()
        fcntl.ioctl(0, termios.TIOCSCTTY, 0)

    try:
        with tempfile.TemporaryDirectory(prefix="ahx-ui-") as workspace, \
                tempfile.TemporaryDirectory(prefix="ahx-home-") as ahx_home:
            Path(workspace, "README.md").write_text("sandbox fixture")
            # 全局与项目提示词：信任后项目文件整体取代全局同名文件，不合并。
            Path(ahx_home, "SYSTEM.md").write_text("GLOBAL-SYSTEM-MARKER")
            Path(ahx_home, "APPEND_SYSTEM.md").write_text("GLOBAL-APPEND-MARKER")
            project = Path(workspace, ".ahx")
            project.mkdir()
            (project / "SYSTEM.md").write_text("PROJECT-SYSTEM-MARKER\n")
            (project / "APPEND_SYSTEM.md").write_text("PROJECT-APPEND-MARKER\n")
            # /model 的目录：两个模型都指向本地模拟服务，用请求里的 model 字段确认切换生效。
            Path(ahx_home, "settings.toml").write_text(
                "[providers.mock]\n"
                'api = "openai-completions"\n'
                f'base_url = "http://127.0.0.1:{server.server_port}/v1"\n'
                '[models.alpha]\nname = "Alpha Mock"\nprovider = "mock"\nmodel = "alpha-model-id"\n'
                '[models.beta]\nname = "Beta Mock"\nprovider = "mock"\nmodel = "beta-model-id"\n'
            )
            # 不读用户的 ~/.ahx/settings.toml 和 AHX_* 变量：结果只取决于脚本参数。
            env = {k: v for k, v in os.environ.items() if not k.startswith("AHX_")}
            env.update(TERM="xterm-256color", COLORTERM="truecolor", AHX_HOME=ahx_home)
            startup_errors(binary, env, workspace)
            process = subprocess.Popen([
                str(binary), "--base-url", f"http://127.0.0.1:{server.server_port}/v1",
                "--model", "smoke-model", "--api-key", "smoke-test",
                "--workspace", workspace, "--no-motion",
            ], stdin=slave, stdout=slave, stderr=slave, env=env, preexec_fn=setup_terminal)
            os.close(slave)
            slave = -1
            expect("信任此目录")
            send(b"\r")  # 默认选中「信任此目录」
            expect("smoke-model")  # 顶栏
            expect("APPEND_SYSTEM.md")  # 启动页的提示词来源
            send(b"\x1bOP")
            expect("快捷键")
            start = len(output)
            send(b"\x1b")
            expect("ahx-ui-", start)  # 关掉帮助后启动页的工作区路径重绘
            turn("\x1b[200~smoke request\n中文粘贴\x1b[201~\r".encode())
            expect("UI smoke")
            assert server.requests[0]["stream"]
            # 默认只读：首个请求声明的工具正好是 read、ls、grep。
            offered = [t["function"]["name"] for t in server.requests[0]["tools"]]
            assert sorted(offered) == ["grep", "ls", "read"], offered
            assert server.requests[1]["messages"][-1]["tool_call_id"] == "smoke-1"
            system = server.requests[0]["messages"][0]
            prompt = system["content"]
            assert system["role"] == "system", system
            assert "GLOBAL" not in prompt, prompt
            order = [prompt.find(s) for s in ("PROJECT-SYSTEM-MARKER", "Use relative paths", "PROJECT-APPEND-MARKER")]
            assert -1 not in order and order == sorted(order), prompt

            send(b"/motion\r")
            expect("动效已开启")
            server.slow_started.clear()
            start = len(output)
            before = len(server.requests)
            send(b"cancel slow request\r")
            read_until(lambda _: len(server.requests) >= before + 1, "慢请求收到")
            read_until(lambda _: server.slow_started.is_set(), "慢请求启动")
            spins = [spin.encode() for spin in "⠋⠙⠹⠸⠼⠴⠦⠧⠏"]
            read_until(lambda data: sum(spin in data[start:] for spin in spins) >= 2, "模型等待动画")
            cancellation_started = time.monotonic()
            send(b"\x1b")
            expect("取消", start)
            assert time.monotonic() - cancellation_started < 1.0, "协作式取消未在一秒内结束"
            models = turn(b"after slow cancel\r")
            assert models == ["smoke-model"] * len(models), models

            server.slow_started.clear()
            start = len(output)
            before = len(server.requests)
            send(b"cancel partial request\r")
            read_until(lambda _: len(server.requests) >= before + 1, "部分回复请求收到")
            read_until(lambda _: server.slow_started.is_set(), "部分回复开始")
            expect("partial response", start)
            cancellation_started = time.monotonic()
            send(b"\x1b")
            # 让终端的 ESC 解析超时消歧，再立即提交下一条消息验证会话可用。
            time.sleep(0.08)
            assert time.monotonic() - cancellation_started < 1.0, "部分回复取消未在一秒内结束"
            models = turn(b"after partial cancel\r")
            assert models == ["smoke-model"] * len(models), models

            # 同 Pi：输入 /model 参数时实时补全；第一下 Enter 补全，第二下执行。
            start = len(output)
            send(b"/model bet")
            expect("beta-model-id", start)
            send(b"\r")
            expect("mock/beta-model-id", start)
            send(b"\r")
            expect("Beta Mock · mock", start)  # 会话里的切换卡片
            assert server.requests[-1]["model"] == "smoke-model"
            models = turn(b"after switch\r")
            assert models == ["beta-model-id"] * len(models), models

            # 同 Pi：Ctrl-P 下一个；Shift-Ctrl-P（kitty 协议编码）与 Alt-P 上一个。以请求里的 model 为准。
            cycles = ((b"\x10", "Alpha Mock", "alpha-model-id"),
                      (b"\x1b[112;6u", "Beta Mock", "beta-model-id"),
                      (b"\x1bp", "Alpha Mock", "alpha-model-id"))
            for keys, name, expected in cycles:
                start = len(output)
                send(keys)
                expect(name, start)
                models = set(turn(b"cycle check\r"))
                assert models == {expected}, (keys, models)

            start = len(output)
            send(b"\x0c")  # Ctrl-L 打开模型选择器
            expect("2/2", start)
            send(b"\x1b")
            resize(master, 60, 18)
            os.killpg(process.pid, signal.SIGWINCH)
            time.sleep(0.12)
            resize(master, 140, 42)
            os.killpg(process.pid, signal.SIGWINCH)
            time.sleep(0.12)
            send(b"\x03")
            read_until(lambda data: b"\x1b[?1049l" in data, "退出全屏")
            assert process.wait(timeout=5) == 0
            assert b"\x1b[?1049h" in output
            assert b"\x1b[?2004h" in output and b"\x1b[?2004l" in output
            assert b"\x1b[?1000l" in output
            assert b"\x1b[>1u" in output and b"\x1b[<1u" in output
            trust_file = Path(ahx_home, "trust.json")
            assert json.loads(trust_file.read_text()) == {os.path.realpath(workspace): True}
            assert trust_file.stat().st_mode & 0o777 == 0o600
            print("PASS: 信任对话框、SYSTEM.md、/model 实时补全与切换、Ctrl-L/Ctrl-P 模型快捷键、全屏、帮助、多行粘贴、SSE、工具往返、动效、取消、缩放、终端恢复")
    finally:
        if process and process.poll() is None:
            process.kill()
            process.wait()
        if args.log:
            args.log.write_bytes(output)
        if slave >= 0:
            os.close(slave)
        os.close(master)
        server.release.set()
        server.shutdown()
        server.server_close()


if __name__ == "__main__":
    main()
