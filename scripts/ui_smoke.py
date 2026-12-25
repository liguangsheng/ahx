#!/usr/bin/env python3
"""使用本地模拟模型和真实 PTY 检查全屏交互；不访问外部模型。"""
import argparse
import base64
import codecs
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
import unicodedata


class Screen:
    """只保留 PTY 上当前字符格及其变化，用于检查可见界面。"""

    def __init__(self, columns, rows):
        self.columns = columns
        self.height = rows
        self.cells = [[" "] * columns for _ in range(rows)]
        self.row = 0
        self.column = 0
        self.scroll_top = 0
        self.scroll_bottom = rows - 1
        self.state = "text"
        self.csi = ""
        self.saved_cursor = (0, 0)
        self.decoder = codecs.getincrementaldecoder("utf-8")()
        self.dirty = set()
        # 每一行的文字，和每个字在第几列。
        self.lines = [("", ())] * rows
        self.frames = []
        self.alternate = None

    def mark(self):
        return len(self.frames)

    def resize(self, columns, rows):
        old = self.cells
        self.columns = columns
        self.height = rows
        self.cells = [
            (old[y][:columns] + [" "] * max(0, columns - len(old[y]))) if y < len(old)
            else [" "] * columns
            for y in range(rows)
        ]
        if self.alternate is not None:
            saved, saved_row, saved_column = self.alternate
            saved = [
                (saved[y][:columns] + [" "] * max(0, columns - len(saved[y]))) if y < len(saved)
                else [" "] * columns
                for y in range(rows)
            ]
            self.alternate = (saved, min(saved_row, rows - 1), min(saved_column, columns))
        self.row = min(self.row, rows - 1)
        self.column = min(self.column, columns)
        self.scroll_top = 0
        self.scroll_bottom = rows - 1
        self.lines = [("", ())] * rows
        self.dirty.update((y, x) for y in range(rows) for x in range(columns))
        self._snapshot()

    def feed(self, data):
        for char in self.decoder.decode(data):
            self._accept(char)
        self._snapshot()

    def _accept(self, char):
        if self.state == "csi":
            if "@" <= char <= "~":
                self._execute_csi(char)
                self.state = "text"
                self.csi = ""
                self._snapshot()
            elif char == "\x1b":
                self.state = "escape"
                self.csi = ""
            else:
                self.csi += char
            return
        if self.state == "osc":
            if char == "\x07":
                self.state = "text"
            elif char == "\x1b":
                self.state = "osc-escape"
            return
        if self.state == "osc-escape":
            self.state = "text" if char == "\\" else "osc"
            return
        if self.state == "escape":
            self.state = "text"
            if char == "[":
                self.state = "csi"
                self.csi = ""
            elif char == "]":
                self.state = "osc"
            elif char == "D":
                self._linefeed()
            elif char == "E":
                self._linefeed()
                self.column = 0
            elif char == "M":
                self._reverse_index()
            elif char == "7":
                self.saved_cursor = (self.row, self.column)
            elif char == "8":
                self.row, self.column = self.saved_cursor
            elif char == "c":
                self._erase(0, 0, self.height - 1, self.columns - 1)
                self.row = self.column = 0
            self._snapshot()
            return
        if char == "\x1b":
            self.state = "escape"
        elif char == "\r":
            self.column = 0
        elif char == "\n":
            self._linefeed()
        elif char == "\b":
            self.column = max(0, self.column - 1)
        elif char == "\t":
            self.column = min(self.columns, (self.column // 8 + 1) * 8)
        elif char >= " " and char != "\x7f":
            self._print(char)

    @staticmethod
    def _width(char):
        category = unicodedata.category(char)
        if unicodedata.combining(char) or category in ("Mn", "Me", "Cf"):
            return 0
        return 2 if unicodedata.east_asian_width(char) in ("W", "F") else 1

    def _put(self, row, column, value):
        if 0 <= row < self.height and 0 <= column < self.columns:
            if self.cells[row][column] != value:
                self.cells[row][column] = value
                self.dirty.add((row, column))

    def _clear_cell(self, row, column):
        value = self.cells[row][column]
        if value is None and column > 0:
            previous = self.cells[row][column - 1]
            if isinstance(previous, str) and previous != " " and self._width(previous[0]) == 2:
                self._put(row, column - 1, " ")
        elif isinstance(value, str) and value != " " and self._width(value[0]) == 2:
            self._put(row, column + 1, " ")
        self._put(row, column, " ")

    def _print(self, char):
        width = self._width(char)
        if width == 0:
            column = self.column - 1
            if column >= 0 and self.cells[self.row][column] is None:
                column -= 1
            if column >= 0 and isinstance(self.cells[self.row][column], str):
                self.cells[self.row][column] += char
                self.dirty.add((self.row, column))
            return
        if self.column >= self.columns or self.column + width > self.columns:
            self._linefeed()
            self.column = 0
        self._clear_cell(self.row, self.column)
        if width == 2:
            self._clear_cell(self.row, self.column + 1)
        self._put(self.row, self.column, char)
        if width == 2:
            self._put(self.row, self.column + 1, None)
        self.column += width

    def _linefeed(self):
        if self.row == self.scroll_bottom:
            self._scroll(self.scroll_top, self.scroll_bottom, 1)
        else:
            self.row = min(self.height - 1, self.row + 1)

    def _reverse_index(self):
        if self.row == self.scroll_top:
            self._scroll(self.scroll_top, self.scroll_bottom, -1)
        else:
            self.row = max(0, self.row - 1)

    def _scroll(self, top, bottom, amount):
        section = self.cells[top:bottom + 1]
        count = min(abs(amount), len(section))
        if count == 0:
            return
        if amount > 0:
            section = section[count:] + [[" "] * self.columns for _ in range(count)]
        else:
            section = [[" "] * self.columns for _ in range(count)] + section[:-count]
        self.cells[top:bottom + 1] = section
        self.dirty.update((y, x) for y in range(top, bottom + 1) for x in range(self.columns))

    def _erase(self, top, left, bottom, right):
        for row in range(max(0, top), min(self.height - 1, bottom) + 1):
            for column in range(max(0, left), min(self.columns - 1, right) + 1):
                self._clear_cell(row, column)

    def _execute_csi(self, final):
        raw = self.csi
        private = raw[:1] if raw[:1] in "?<>!=" else ""
        body = raw[1:] if private else raw
        parts = body.split(";")

        def arg(index, default=1):
            value = parts[index] if index < len(parts) else ""
            return int(value) if value.isdigit() and int(value) else default

        if private == "?" and final in "hl" and "1049" in body.split(";"):
            if final == "h" and self.alternate is None:
                self.alternate = (self.cells, self.row, self.column)
                self.cells = [[" "] * self.columns for _ in range(self.height)]
                self.row = self.column = 0
                self.dirty.update((y, x) for y in range(self.height) for x in range(self.columns))
            elif final == "l" and self.alternate is not None:
                old = self.cells
                saved, saved_row, saved_column = self.alternate
                self.cells = [
                    (saved[y][:self.columns] + [" "] * max(0, self.columns - len(saved[y]))) if y < len(saved)
                    else [" "] * self.columns
                    for y in range(self.height)
                ]
                self.row = min(saved_row, self.height - 1)
                self.column = min(saved_column, self.columns)
                self.alternate = None
                for y in range(self.height):
                    for x in range(self.columns):
                        old_cell = old[y][x] if y < len(old) and x < len(old[y]) else " "
                        if old_cell != self.cells[y][x]:
                            self.dirty.add((y, x))
            return
        if private:
            return
        count = arg(0)
        if final in "Hf":
            self.row = min(self.height - 1, max(0, arg(0) - 1))
            self.column = min(self.columns - 1, max(0, arg(1) - 1))
        elif final == "A":
            self.row = max(0, self.row - count)
        elif final == "B":
            self.row = min(self.height - 1, self.row + count)
        elif final == "C":
            self.column = min(self.columns, self.column + count)
        elif final == "D":
            self.column = max(0, self.column - count)
        elif final == "E":
            self.row = min(self.height - 1, self.row + count)
            self.column = 0
        elif final == "F":
            self.row = max(0, self.row - count)
            self.column = 0
        elif final == "G":
            self.column = min(self.columns - 1, max(0, count - 1))
        elif final == "d":
            self.row = min(self.height - 1, max(0, count - 1))
        elif final == "J":
            mode = arg(0, 0)
            if mode == 0:
                self._erase(self.row, self.column, self.height - 1, self.columns - 1)
            elif mode == 1:
                self._erase(0, 0, self.row, self.column)
            elif mode in (2, 3):
                self._erase(0, 0, self.height - 1, self.columns - 1)
        elif final == "K":
            mode = arg(0, 0)
            if mode == 0:
                self._erase(self.row, self.column, self.row, self.columns - 1)
            elif mode == 1:
                self._erase(self.row, 0, self.row, self.column)
            elif mode == 2:
                self._erase(self.row, 0, self.row, self.columns - 1)
        elif final == "X":
            self._erase(self.row, self.column, self.row, self.column + count - 1)
        elif final == "s":
            self.saved_cursor = (self.row, self.column)
        elif final == "u":
            self.row, self.column = self.saved_cursor
        elif final == "r":
            self.scroll_top = max(0, arg(0) - 1)
            self.scroll_bottom = min(self.height - 1, arg(1, self.height) - 1)
            self.row = self.column = 0
        elif final in "ST":
            self._scroll(self.scroll_top, self.scroll_bottom, count if final == "S" else -count)
        elif final == "L":
            self._scroll(self.row, self.scroll_bottom, -count)
        elif final == "M":
            self._scroll(self.row, self.scroll_bottom, count)
        self._snapshot()

    def _line(self, row):
        text = []
        columns = []
        for column, cell in enumerate(self.cells[row]):
            if cell is not None:
                for char in cell:
                    text.append(char)
                    columns.append(column)
        while text and text[-1] == " ":
            text.pop()
            columns.pop()
        return "".join(text), columns

    def _snapshot(self):
        if not self.dirty:
            return
        # 只重算变过的行：流光每一格都要记一次，整屏重算会跟不上输出，机器忙时误报超时。
        for row in {row for row, _ in self.dirty}:
            text, columns = self._line(row)
            self.lines[row] = (text, tuple(columns))
        lines, columns = zip(*self.lines)
        self.frames.append((lines, columns, frozenset(self.dirty)))
        self.dirty.clear()

    @property
    def text(self):
        lines = [self._line(row)[0] for row in range(self.height)]
        while lines and not lines[-1]:
            lines.pop()
        return "\n".join(lines)

    def has_drawn(self, text, since):
        for rows, positions, changed in self.frames[since:]:
            for row_number, line in enumerate(rows):
                start = line.find(text)
                while start >= 0:
                    if any((row_number, column) in changed for column in positions[row_number][start:start + len(text)]):
                        return True
                    start = line.find(text, start + 1)
        return False

    def distinct_drawn(self, texts, since):
        return sum(self.has_drawn(text, since) for text in texts)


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
        if messages[0]["content"].startswith("You name a coding session"):
            # 起名的请求。看不出要做什么的不起。
            name = "-" if "carry on" in user and "tidy" not in user else "Tidy the logs"
            event = json.dumps({"choices": [{"index": 0, "delta": {"content": name}, "finish_reason": "stop"}]})
            self.wfile.write(f"data: {event}\n\ndata: [DONE]\n\n".encode())
            return
        if "slow: " in str(user):
            time.sleep(0.6)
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
        if user == "hangup smoke":
            command = "echo $$ > hangup.pid; exec sleep 60"
            choice = {"index": 0, "delta": {"tool_calls": [{"index": 0, "id": "hangup", "type": "function", "function": {"name": "bash", "arguments": json.dumps({"command": command})}}]}, "finish_reason": "tool_calls"}
        elif user == "todo smoke":
            results = [m["content"] for m in messages if m["role"] == "tool"]
            task = lambda name: {"name": name, "description": f"{name} in detail"}
            steps = [
                {"action": "set", "phases": [
                    {"name": "Build", "tasks": [task("Write state"), task("Write tool")]},
                    {"name": "Docs", "tasks": [task("Update README")]},
                ]},
                {"action": "transition", "workingOn": "Writing the state module", "transitions": [
                    {"phase": "Build", "task": "Write state", "status": "in_progress"},
                ]},
            ]
            if len(results) < len(steps):
                call = {"name": "todo", "arguments": json.dumps(steps[len(results)])}
                choice = {"index": 0, "delta": {"tool_calls": [{"index": 0, "id": f"todo-{len(results)}", "type": "function", "function": call}]}, "finish_reason": "tool_calls"}
            else:
                assert results[-1].startswith("Todo: 1 active · 2 pending\nWorking on: Writing the state module"), results
                choice = {"index": 0, "delta": {"content": "TODO_PLANNED"}, "finish_reason": "stop"}
        elif user == "after todo compaction":
            # 压缩后补发的计划写在会话里，并排在用户的话之前。
            assert messages[-2]["role"] == "user" and "Todo plan after compaction:" in messages[-2]["content"], messages[-3:]
            assert "[in_progress] Write state" in messages[-2]["content"], messages[-2]
            choice = {"index": 0, "delta": {"content": "TODO_RESTORED"}, "finish_reason": "stop"}
        elif "<role>" in messages[0].get("content", ""):
            # 达成之前复核的子代理。慢一点，看得到写着目标的那一行。
            time.sleep(0.5)
            choice = {"index": 0, "delta": {"content": "Both are there.\nVERDICT: met"}, "finish_reason": "stop"}
        elif str(user).startswith("[goal"):
            told = any("What is missing: the other half" in str(m.get("content")) for m in messages)
            if "a separate reviewer of its work" in user:
                verdict = {"ok": told, "reason": "both halves" if told else "the other half"}
                choice = {"index": 0, "delta": {"content": json.dumps(verdict)}, "finish_reason": "stop"}
            else:
                choice = {"index": 0, "delta": {"content": "GOAL_BOTH" if told else "GOAL_HALF"}, "finish_reason": "stop"}
        elif user in ("ask smoke", "ask again"):
            replies = [m["content"] for m in messages if m["role"] == "tool"]
            if len(replies) < (1 if user == "ask smoke" else 2):
                option = lambda label, **more: {"label": label, "description": f"{label} in detail", **more}
                questions = [
                    {"question": "Which layout?", "header": "Layout", "options": [
                        option("Columns", preview="```\nCOLUMNS_SKETCH\n```"), option("Rows", preview="ROWS_SKETCH")]},
                    {"question": "Which features?", "header": "Features", "multiSelect": True, "options": [option("Search"), option("Export")]},
                ]
                call = {"name": "ask_user_question", "arguments": json.dumps({"questions": questions})}
                choice = {"index": 0, "delta": {"tool_calls": [{"index": 0, "id": f"ask-{len(replies)}", "type": "function", "function": call}]}, "finish_reason": "tool_calls"}
            else:
                expected = {
                    "ask smoke": 'User has answered your questions: "Which layout?"="Rows". selected preview: ROWS_SKETCH. '
                                 '"Which features?"="Search, my own". You can now continue with the user\'s answers in mind.',
                    "ask again": "User declined to answer questions",
                }[user]
                assert replies[-1] == expected, replies
                choice = {"index": 0, "delta": {"content": f"{user} done"}, "finish_reason": "stop"}
        elif "context summarization assistant" in messages[0].get("content", ""):
            choice = {"index": 0, "delta": {"content": "## Goal\\nPreserve the smoke-test context."}, "finish_reason": "stop"}
        elif user in ("queue start", "queue abort"):
            marker = "QUEUE_ABORT_WAIT" if user == "queue abort" else "QUEUE_TOOL_WAIT"
            call_id = "queue-abort-block" if user == "queue abort" else "queue-block"
            command = f"printf {marker}; while [ ! -f queue-release ]; do sleep 0.02; done"
            choice = {"index": 0, "delta": {"tool_calls": [{"index": 0, "id": call_id, "type": "function", "function": {"name": "bash", "arguments": json.dumps({"command": command})}}]}, "finish_reason": "tool_calls"}
        elif user == "QUEUE_STEER":
            assert not any(m["role"] == "user" and m["content"] == "QUEUE_FOLLOW" for m in messages)
            if messages[-1]["role"] != "tool":
                assert any(m["role"] == "tool" and m["tool_call_id"] == "queue-block" for m in messages)
                choice = {"index": 0, "delta": {"tool_calls": [{"index": 0, "id": "queue-read", "type": "function", "function": {"name": "read", "arguments": json.dumps({"path": "README.md"})}}]}, "finish_reason": "tool_calls"}
            else:
                choice = {"index": 0, "delta": {"content": "QUEUE_CURRENT_DONE"}, "finish_reason": "stop"}
        elif user == "parallel tool smoke":
            if messages[-1]["role"] != "tool":
                commands = [
                    ("parallel-a", "parallel-b", "PARALLEL_A_DONE"),
                    ("parallel-b", "parallel-a", "PARALLEL_B_DONE"),
                ]
                calls = []
                for index, (ready, other, marker) in enumerate(commands):
                    command = (
                        f"printf ready > {ready}; "
                        f"for i in $(seq 1 100); do "
                        f"[ -e {other} ] && {{ printf {marker}; exit 0; }}; "
                        "sleep 0.02; done; exit 1"
                    )
                    calls.append({
                        "index": index,
                        "id": f"parallel-{index}",
                        "type": "function",
                        "function": {"name": "bash", "arguments": json.dumps({"command": command})},
                    })
                choice = {"index": 0, "delta": {"tool_calls": calls}, "finish_reason": "tool_calls"}
            else:
                results = [message for message in messages if message["role"] == "tool"][-2:]
                assert [message["tool_call_id"] for message in results] == ["parallel-0", "parallel-1"], results
                assert "PARALLEL_A_DONE" in results[0]["content"], results
                assert "PARALLEL_B_DONE" in results[1]["content"], results
                choice = {"index": 0, "delta": {"content": "PARALLEL_TOOLS_COMPLETED"}, "finish_reason": "stop"}
        elif user == "diff smoke":
            if messages[-1]["role"] != "tool":
                files = {
                    "notes.txt": "".join(f"note {line}\n" for line in range(1, 16)),
                    "src/main.rs": "fn main() {\n    run();\n}\n",
                }
                calls = [
                    {
                        "index": index,
                        "id": f"diff-{index}",
                        "type": "function",
                        "function": {"name": "write", "arguments": json.dumps({"path": path, "content": content})},
                    }
                    for index, (path, content) in enumerate(files.items())
                ]
                choice = {"index": 0, "delta": {"tool_calls": calls}, "finish_reason": "tool_calls"}
            else:
                # diff 只给界面看，不发给模型。
                results = [(m["tool_call_id"], m["content"]) for m in messages if m["role"] == "tool"][-2:]
                assert results == [
                    ("diff-0", "Successfully wrote to notes.txt"),
                    ("diff-1", "Successfully wrote to src/main.rs"),
                ], results
                choice = {"index": 0, "delta": {"content": "DIFF_COMPLETED"}, "finish_reason": "stop"}
        elif user == "QUEUE_FOLLOW":
            assert any(m["role"] == "assistant" and m.get("content") == "QUEUE_CURRENT_DONE" for m in messages)
            choice = {"index": 0, "delta": {"content": "QUEUE_FOLLOW_DONE"}, "finish_reason": "stop"}
        elif messages[-1]["role"] != "tool":
            choice = {"index": 0, "delta": {"tool_calls": [{"index": 0, "id": "smoke-1", "type": "function", "function": {"name": "read", "arguments": json.dumps({"path": "README.md"})}}]}, "finish_reason": "tool_calls"}
        else:
            assert messages[-1]["content"] == "sandbox fixture"
            choice = {"index": 0, "delta": {"content": "## UI smoke\n\n你好，界面已就绪。"}, "finish_reason": "stop"}
        try:
            # 每个成功响应的 prompt_tokens 使用请求序号，确保顶栏变化可作为轮次结束信号。
            prompt_tokens = len(self.server.requests)
            usage = {
                "prompt_tokens": prompt_tokens,
                "completion_tokens": 2,
                "total_tokens": prompt_tokens + 2,
            }
            event = json.dumps({"choices": [choice], "usage": usage}, ensure_ascii=False)
            self.wfile.write(f"data: {event}\n\ndata: [DONE]\n\n".encode())
            self.wfile.flush()
        except (BrokenPipeError, ConnectionResetError):
            pass


PALETTE = ("21352f", "e07a5f", "9cc47e", "d8ae62", "6a9fd4", "c792b4", "5fbfa0", "b5ad98",
           "5e776f", "ee9c84", "b9da9d", "eacb8c", "94bde8", "ddb2ce", "88d7be", "f3ecdc")


def answer(master, data):
    """像真实终端一样回答颜色和设备属性查询，否则程序要等到超时才开始画。"""
    colors = {b"10": "e6dcc4", b"11": "101c1b"}
    colors.update({b"4;%d" % index: color for index, color in enumerate(PALETTE)})
    for target, attributes in re.findall(rb"\x1b\]([\d;]+);\?\x07|(\x1b\[c)", data):
        if attributes:
            os.write(master, b"\x1b[?62c")
        else:
            color = colors[target]
            red, green, blue = (color[index:index + 2] * 2 for index in (0, 2, 4))
            os.write(master, b"\x1b]%s;rgb:%s\x07" % (target, f"{red}/{green}/{blue}".encode()))


def resize(fd, width, height, screen=None):
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", height, width, 0, 0))
    if screen is not None:
        screen.resize(width, height)


def startup_errors(binary, env, workspace):
    # 工具选择写错时在进入全屏前报错退出，不需要终端。
    base = [str(binary), "--base-url", "http://127.0.0.1:1/v1", "--model", "m",
            "--api-key", "k", "--workspace", workspace]

    def fails(extra, needle, home=None):
        # 强制打开回溯：报错里仍然不应出现栈回溯。
        run_env = dict(env, AHX_HOME=home or env["AHX_HOME"], RUST_BACKTRACE="1", RUST_LIB_BACKTRACE="1")
        result = subprocess.run(base + extra + ["probe"], env=run_env, stdin=subprocess.DEVNULL,
                                capture_output=True, text=True, timeout=10)
        assert result.returncode == 1 and needle in result.stderr, (extra, result.stderr)
        assert "backtrace" not in result.stderr.lower(), (extra, result.stderr)

    fails(["--tools", "nope"], "--tools：未知工具 'nope'")
    fails(["--exclude-tools", "nope"], "--exclude-tools：未知工具 'nope'")
    fails(["--tools", "read,+write"], "混用")
    fails(["--tools", "+wr*"], "+wr*")
    # 剔除没有增删语义：带 + / - 的条目报错，不能静默地什么也没剔掉。
    for entry in ("-write", "+write", "-wr*"):
        fails([f"--exclude-tools={entry}"], f"不能带 + / - 前缀：{entry}")
    fails(["--exclude-tools", "-write"], "不能带 + / - 前缀：-write")
    removed_flag = subprocess.run(base + ["--allow-write", "probe"], env=env,
                                  stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=10)
    assert removed_flag.returncode == 2 and "unexpected argument" in removed_flag.stderr, (
        removed_flag.returncode, removed_flag.stderr
    )
    removed_env = dict(env, AHX_ALLOW_WRITE="true")
    removed_setting = subprocess.run(base + ["probe"], env=removed_env,
                                     stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=10)
    assert removed_setting.returncode == 1 and "AHX_ALLOW_WRITE 已移除" in removed_setting.stderr, (
        removed_setting.returncode, removed_setting.stderr
    )
    with tempfile.TemporaryDirectory(prefix="ahx-home-") as home:
        Path(home, "settings.json").write_text('{"allowWrite": true}\n')
        fails([], "allowWrite 已移除", home)
    with tempfile.TemporaryDirectory(prefix="ahx-home-") as home:
        Path(home, "settings.json").write_text('{"defaultTools": ["nope"]}\n')
        fails([], "defaultTools：未知工具 'nope'", home)


def open_terminal(command, env, controlling=True):
    master, slave = pty.openpty()
    resize(slave, 120, 36)

    def setup():
        os.setsid()
        if controlling:
            fcntl.ioctl(0, termios.TIOCSCTTY, 0)

    process = subprocess.Popen(command, stdin=slave, stdout=slave, stderr=slave, env=env, preexec_fn=setup)
    os.close(slave)
    return process, master


def watch(process, master):
    """返回画面、到目前为止的原始输出，以及等画面满足条件的函数。"""
    screen, output = Screen(120, 36), bytearray()

    def wait(label, ready):
        deadline = time.monotonic() + 8
        while not ready(screen.text):
            assert time.monotonic() < deadline and process.poll() is None, f"等待 {label} 超时\n{screen.text}"
            if select.select([master], [], [], 0.05)[0]:
                chunk = os.read(master, 65536)
                output.extend(chunk)
                answer(master, chunk)
                screen.feed(chunk)

    return screen, output, wait


def questions_wait_for_the_user(command, env):
    process, master = open_terminal(command + ["--tools", "+ask_user_question", "ask smoke"], env)
    screen, output, wait = watch(process, master)
    try:
        wait("提问对话框", lambda text: "Which layout?" in text and "COLUMNS_SKETCH" in text)
        # 设置标题等转义序列也以 BEL 结尾，去掉之后还有的才是响铃。
        assert b"\x07" in re.sub(rb"\x1b\][^\x07\x1b]*(\x07|\x1b\\\\)", b"", output), "弹出时应响铃"
        os.write(master, b"\x1b[B")
        wait("预览跟着光标", lambda text: "ROWS_SKETCH" in text and "COLUMNS_SKETCH" not in text)
        os.write(master, b"2")
        wait("下一题", lambda text: "Which features?" in text and "■ Layout" in text)
        os.write(master, b"13my own\t")
        wait("提交页", lambda text: "Ready to submit your answers?" in text and "→ Search, my own" in text)
        os.write(master, b"\r")
        # 回答是用户做的决定，一轮结束后仍然看得到。
        wait("交回答案", lambda text: "● Completed in" in text and "Ask Layout · Features" in text)

        os.write(master, b"ask again\r")
        wait("再次提问", lambda text: "□ Layout" in text)
        os.write(master, b"\x1b")
        wait("放弃回答", lambda text: "ask again done" in text and text.count("● Completed in") == 2)
        assert "✗ no answer" in screen.text, screen.text
        os.write(master, b"\x04")
        assert process.wait(timeout=5) == 0
    finally:
        if process.poll() is None:
            process.kill()
            process.wait()
        os.close(master)


def todo_panel_follows_the_session(command, env):
    process, master = open_terminal(command + ["--tools", "+todo", "todo smoke"], env)
    screen, _, wait = watch(process, master)
    plan = ["1. Build · 0/2", "∼ Writing the state module", "● Write state", "○ Write tool", "2. Docs · 0/1"]
    try:
        wait("计划面板", lambda text: "TODO_PLANNED" in text and all(line in text for line in plan))
        rows = screen.text.splitlines()
        first = next(index for index, row in enumerate(rows) if plan[0] in row)
        assert all(line in rows[first + offset] for offset, line in enumerate(plan)), rows
        assert rows[first + len(plan)].startswith(" ──"), "面板应紧接在输入框上方"

        os.write(master, b"/compact\r")
        wait("压缩", lambda text: "▸ Compacted from" in text)
        os.write(master, b"after todo compaction\r")
        wait("压缩后的回复", lambda text: "TODO_RESTORED" in text)
        assert "Todo plan after compaction" not in screen.text, "补发的计划不应显示在会话流里"

        os.write(master, b"/new\r")
        wait("新会话没有计划", lambda text: "Build" not in text and "New session started" in text)
        loaded = dict(re.findall(r"^   (Tools|Plugins) +(.+?) *$", screen.text, re.M))
        assert loaded["Tools"] == "read · bash · edit · write · todo", screen.text
        # 目标没有工具，总是启用。
        version = r"v\d+\.\d+\.\d+"
        assert re.fullmatch(f"todo {version} · goal {version} · rename {version}", loaded["Plugins"]), f"只列启用的插件，带版本号：{loaded}"
        os.write(master, b"\x04")
        assert process.wait(timeout=5) == 0
    finally:
        if process.poll() is None:
            process.kill()
            process.wait()
        os.close(master)


def goal_runs_until_it_is_met(command, env):
    process, master = open_terminal(command, env)
    screen, _, wait = watch(process, master)
    try:
        wait("启动", lambda text: "128k" in text)
        os.write(master, b"/goal both halves\r")
        wait("写着目标的那一行", lambda text: " ◎ both halves · " in text)
        wait("目标达成", lambda text: "● Goal met  both halves" in text and "● Completed in" in text)
        rows = [row.strip() for row in screen.text.splitlines() if row.strip()]
        first = rows.index("▌  /goal both halves")
        expected = ["GOAL_HALF", "○ Not yet  the other half", "GOAL_BOTH", "● Goal met  both halves"]
        assert all(row.startswith(line) for row, line in zip(rows[first + 1:], expected)), rows
        assert "◎ both halves" not in screen.text, "达成之后不再写着目标"
        os.write(master, b"/goal\r")
        wait("没有目标", lambda text: "No goal set" in text)
        os.write(master, b"\x04")
        assert process.wait(timeout=5) == 0
    finally:
        if process.poll() is None:
            process.kill()
            process.wait()
        os.close(master)


def a_new_session_gets_a_name(command, env):
    settings = Path(env["AHX_HOME"], "settings.json")
    original = settings.read_text()
    settings.write_text(json.dumps({**json.loads(original), "autoName": {"enabled": True}}))
    process, master = open_terminal(command, env)
    screen, output, wait = watch(process, master)
    done = lambda count: lambda text: text.count("● Completed in") == count
    try:
        wait("启动", lambda text: "128k" in text)
        os.write(master, b"slow: carry on\r")
        wait("忙", lambda text: re.search(r"\ds ─", text))
        time.sleep(0.2)
        assert "Tidy the logs" not in screen.text, "看不出要做什么时不起名"
        # 忙时插的话，模型读到时也算。
        os.write(master, b"tidy the logs\r")
        wait("名字", lambda text: "Tidy the logs" in text)
        wait("第一轮", done(1))
        # 标题在画完这一帧之后才写，要等。
        wait("终端标题", lambda _: b"ahx - Tidy the logs - " in output)

        os.write(master, b"/name My own\r")
        wait("自己起的", lambda text: "Session name set: My own" in text and "Tidy the logs" not in text)
        os.write(master, b"/rename\r")
        wait("重新起的", lambda text: "Session name set: Tidy the logs" in text)
        os.write(master, b"/new\r")
        wait("新会话", lambda text: "New session started" in text and "Tidy the logs" not in text)
        os.write(master, b"/goal both halves\r")
        wait("照目标起名", lambda text: "Tidy the logs" in text)
        wait("目标达成", lambda text: "● Goal met" in text and done(1)(text))
        os.write(master, b"/new\r")
        wait("又一个新会话", lambda text: "New session started" in text and "Tidy the logs" not in text)
        os.write(master, b"tidy again\r")
        wait("照第一句话起名", lambda text: "Tidy the logs" in text)
        os.write(master, b"\x04")
        assert process.wait(timeout=5) == 0
    finally:
        settings.write_text(original)
        if process.poll() is None:
            process.kill()
            process.wait()
        os.close(master)


def a_model_chosen_while_busy_waits(command, env, server, workspace):
    # 以请求里的 model 为准。
    release = Path(workspace, "queue-release")
    process, master = open_terminal(command, env)
    screen, _, wait = watch(process, master)
    window = lambda text, size: re.search(rf"─ {re.escape(size)} *$", text, re.M)
    try:
        # 正在跑的这一轮，连同插进来的话，都用原来的；排着的下一句才用新的。
        wait("启动", lambda text: window(text, "128k"))
        before = len(server.requests)
        os.write(master, b"queue start\r")
        wait("命令在跑", lambda text: "QUEUE_TOOL_WAIT" in text)
        os.write(master, b"\x10")
        wait("忙时选好", lambda text: "Switched to Alpha Mock from the next turn" in text)
        os.write(master, b"QUEUE_STEER\rQUEUE_FOLLOW\x1b[13;3u")
        wait("两条消息排队", lambda text: "↳ QUEUE_STEER" in text and "↳ QUEUE_FOLLOW" in text)
        assert window(screen.text, "128k"), screen.text
        release.touch()
        wait("排着的那一轮", lambda text: "QUEUE_FOLLOW_DONE" in text and window(text, "1.0k"))
        release.unlink()
        models = [request["model"] for request in server.requests[before:]]
        assert models == ["smoke-model"] * 3 + ["alpha-model-id"], models

        # 目标每评估一次算一轮：评估还用原来的，接着做的、再评估的和复核的都用新的。
        os.write(master, b"/new\r")
        wait("新会话", lambda text: "New session started" in text)
        before = len(server.requests)
        os.write(master, b"/goal slow: both halves\r")
        wait("目标在跑", lambda text: " ◎ slow: both halves" in text)
        os.write(master, b"\x10")
        wait("再选一个", lambda text: "Switched to Beta Mock from the next turn" in text)
        wait("目标达成", lambda text: "● Goal met" in text and "● Completed in" in text)
        models = [request["model"] for request in server.requests[before:]]
        assert models == ["alpha-model-id"] * 2 + ["beta-model-id"] * 3, models
        os.write(master, b"\x04")
        assert process.wait(timeout=5) == 0
    finally:
        if process.poll() is None:
            process.kill()
            process.wait()
        os.close(master)


def switched_model_survives_restart(command, restart, env, server):
    # 第二次启动不带模型和地址，用请求里的 model 字段确认沿用了上次切换的模型。
    settings = Path(env["AHX_HOME"], "settings.json")
    original, requests = settings.read_bytes(), len(server.requests)
    for arguments, started, keys, finished in (
        (command, "smoke-model", b"\x10\x10", "Switched to Beta Mock"),
        (restart, "Beta Mock", b"after restart\r", "UI smoke"),
    ):
        process, master = open_terminal(arguments, env)
        _, _, wait = watch(process, master)
        try:
            wait(f"启动模型 {started}", lambda text: started in text)
            os.write(master, keys)
            wait(finished, lambda text: finished in text)
            os.write(master, b"\x04")
            assert process.wait(timeout=5) == 0
        finally:
            if process.poll() is None:
                process.kill()
                process.wait()
            os.close(master)
    models = [request["model"] for request in server.requests[requests:]]
    assert models == ["beta-model-id"] * 2, models
    assert settings.read_bytes() == original, "不应改写用户的 settings.json"


def closing_terminal_ends_an_idle_session(command, env):
    # 不归那个终端管时收不到 SIGHUP，也要自己发现终端没了，不能留在后台空转。
    for controlling in (True, False):
        process, master = open_terminal(command, env, controlling)
        try:
            _, _, wait = watch(process, master)
            wait("启动", lambda text: "128k" in text)
        finally:
            os.close(master)
        try:
            code = process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()
            code = "还在运行"
        assert code == 129, f"关闭终端后没有正常退出（控制终端：{controlling}）：{code}"


def closing_terminal_ends_commands(command, env, workspace):
    # 关闭终端后 ahx 应正常退出，并结束仍在执行的命令。
    process, master = open_terminal(command + ["hangup smoke"], env)
    pid_file = Path(workspace, "hangup.pid")
    deadline = time.monotonic() + 10
    while not (pid_file.exists() and pid_file.read_text().endswith("\n")):
        assert time.monotonic() < deadline and process.poll() is None, "命令没有启动"
        if select.select([master], [], [], 0.05)[0]:
            answer(master, os.read(master, 65536))
    command_pid = int(pid_file.read_text())
    os.close(master)
    assert process.wait(timeout=8) == 129, f"关闭终端后没有正常退出：{process.returncode}"

    def alive():
        try:
            os.kill(command_pid, 0)
            return True
        except ProcessLookupError:
            return False

    deadline = time.monotonic() + 2
    while alive() and time.monotonic() < deadline:
        time.sleep(0.02)
    if alive():
        os.kill(command_pid, signal.SIGKILL)
        raise AssertionError("终端关闭后命令仍在运行")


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
    screen = Screen(120, 36)
    resize(slave, 120, 36, screen)
    process = None
    last_send_mark = screen.mark()

    def receive():
        if not select.select([master], [], [], 0.1)[0]:
            return False
        try:
            chunk = os.read(master, 65536)
        except OSError:
            return False
        if not chunk:
            return False
        output.extend(chunk)
        answer(master, chunk)
        screen.feed(chunk)
        return True

    def read_until(predicate, label, timeout=8):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if predicate(screen):
                return
            if not receive() and process and process.poll() is not None:
                break
        raise AssertionError(f"等待 {label} 超时；程序状态 {process.poll()}")

    def read_raw_until(predicate, label, timeout=8):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if predicate(bytes(output)):
                return
            if not receive() and process and process.poll() is not None:
                break
        raise AssertionError(f"等待 {label} 超时；程序状态 {process.poll()}")

    def expect(text, start=None):
        marker = 0 if start is None else start
        read_until(lambda current: current.has_drawn(text, marker), text)

    def send(data):
        nonlocal last_send_mark
        last_send_mark = screen.mark()
        os.write(master, data)

    active_model = ["smoke-model"]
    last_used = [0]

    def count_tokens(value):
        if value < 1_000:
            return str(value)
        if value < 10_000:
            return f"{value / 1_000:.1f}k"
        if value < 1_000_000:
            return f"{value // 1_000 + int(value % 1_000 >= 500)}k"
        if value < 10_000_000:
            return f"{value / 1_000_000:.1f}M"
        return f"{value // 1_000_000 + int(value % 1_000_000 >= 500_000)}M"

    def expect_context():
        # 输入框的下边线是刻度尺：粗线后面写已用的，右端写窗口大小。
        windows = {"alpha-model-id": 1_024, "beta-model-id": 2_048}
        window = windows.get(active_model[0], 128_000)
        used, total = count_tokens(last_used[0]), count_tokens(window)
        ruler = re.compile(rf"^ ━* {re.escape(used)} ─* {re.escape(total)} *$", re.M)
        read_until(lambda current: ruler.search(current.text), f"上下文占用 {used} / {total}")

    def turn(message):
        # 每次正常模型回复以最后一次服务端上报的 prompt + completion 覆盖占用。
        before = len(server.requests)
        mark = screen.mark()
        send(message)
        read_until(lambda _: len(server.requests) >= before + 2,
                   f"本轮请求 ({before} -> {len(server.requests)})")
        last_used[0] = len(server.requests) + 2
        expect_context()
        return [request["model"] for request in server.requests[before:]]

    def setup_terminal():
        os.setsid()
        fcntl.ioctl(0, termios.TIOCSCTTY, 0)

    try:
        with tempfile.TemporaryDirectory(prefix="ahx-ui-") as workspace, \
                tempfile.TemporaryDirectory(prefix="ahx-home-") as ahx_home:
            Path(workspace, "README.md").write_text("sandbox fixture")
            Path(workspace, "src").mkdir()
            Path(workspace, "src", "main.rs").write_text("fn main() {}\n")
            Path(workspace, "AGENTS.md").write_text("AGENTS-MARKER\n")
            # 全局与项目提示词：信任后项目文件整体取代全局同名文件，不合并。
            Path(ahx_home, "SYSTEM.md").write_text("GLOBAL-SYSTEM-MARKER")
            Path(ahx_home, "APPEND_SYSTEM.md").write_text("GLOBAL-APPEND-MARKER")
            skill_dir = Path(ahx_home, "skills", "inspect")
            skill_dir.mkdir(parents=True)
            (skill_dir / "SKILL.md").write_text(
                "---\nname: inspect\ndescription: Inspect the smoke workspace\n---\nSKILL-BODY-MARKER\n"
            )
            project = Path(workspace, ".ahx")
            project.mkdir()
            (project / "SYSTEM.md").write_text("PROJECT-SYSTEM-MARKER\n")
            (project / "APPEND_SYSTEM.md").write_text("PROJECT-APPEND-MARKER\n")
            # /model 的目录：两个模型都指向本地模拟服务，用请求里的 model 字段确认切换生效。
            Path(ahx_home, "settings.json").write_text(json.dumps({
                "providers": {
                    "mock": {
                        "api": "openai-completions",
                        "baseUrl": f"http://127.0.0.1:{server.server_port}/v1",
                    }
                },
                "models": {
                    "alpha": {"name": "Alpha Mock", "provider": "mock", "model": "alpha-model-id", "contextWindow": 1024},
                    "beta": {"name": "Beta Mock", "provider": "mock", "model": "beta-model-id", "contextWindow": 2048},
                },
                "compaction": {"enabled": True, "reserveTokens": 0, "keepRecentTokens": 1},
                "externalEditor": f"{ahx_home}/editor --wait",
                # 多出来的请求会打乱下面对请求次序的检查，单独测。
                "autoName": {"enabled": False},
            }, ensure_ascii=False))
            editor = Path(ahx_home, "editor")
            editor.write_text("#!/bin/sh\nprintf 'EDITED %s' \"$(cat \"$2\")\" > \"$2\"\n")
            editor.chmod(0o755)
            # 不读用户的 ~/.ahx/settings.json 和 AHX_* 变量：结果只取决于脚本参数。
            # 去掉桌面变量后复制走 OSC 52，不会改动真正的剪贴板。
            desktop = ("DISPLAY", "WAYLAND_DISPLAY", "TMUX")
            env = {k: v for k, v in os.environ.items() if not k.startswith("AHX_") and k not in desktop}
            env.update(TERM="xterm-256color", COLORTERM="truecolor", HOME=ahx_home, AHX_HOME=ahx_home)
            startup_errors(binary, env, workspace)
            launch = [
                str(binary), "--base-url", f"http://127.0.0.1:{server.server_port}/v1",
                "--model", "smoke-model", "--api-key", "smoke-test",
                "--workspace", workspace, "--no-motion",
            ]
            process = subprocess.Popen(launch + ["launch prompt"], stdin=slave, stdout=slave,
                                       stderr=slave, env=env, preexec_fn=setup_terminal)
            os.close(slave)
            slave = -1
            expect("Project trust")
            send(b"\r")  # 默认选中 Trust
            expect("smoke-model")  # 状态栏
            expect(".ahx/APPEND_SYSTEM.md")  # 启动头里的提示词来源
            read_until(lambda _: len(server.requests) >= 2, "命令行首条消息完成")
            expect("UI smoke")
            assert server.requests[0]["messages"][-1] == {"role": "user", "content": "launch prompt"}
            last_used[0] = len(server.requests) + 2
            expect_context()  # 初始回复用量
            send(b"\x1bOP")
            expect("Restore queued messages")
            turn("\x1b[200~smoke request\n中文粘贴\x1b[201~\r".encode())
            expect("UI smoke")
            assert server.requests[0]["stream"]
            # 默认工具同 Pi：read、bash、edit、write，顺序也一致。
            offered = [t["function"]["name"] for t in server.requests[0]["tools"]]
            assert offered == ["read", "bash", "edit", "write"], offered
            parallel_start = len(server.requests)
            parallel_models = turn(b"parallel tool smoke\r")
            assert parallel_models == ["smoke-model"] * len(parallel_models), parallel_models
            expect("PARALLEL_TOOLS_COMPLETED")
            parallel_messages = server.requests[parallel_start + 1]["messages"]
            tool_calls = [
                message["tool_calls"]
                for message in parallel_messages
                if message["role"] == "assistant" and message.get("tool_calls")
            ][-1]
            tool_results = [message for message in parallel_messages if message["role"] == "tool"]
            assert len(tool_calls) == 2, tool_calls
            assert [message["tool_call_id"] for message in tool_results[-2:]] == ["parallel-0", "parallel-1"], tool_results
            assert server.requests[1]["messages"][-1]["tool_call_id"] == "smoke-1"

            # 零碎的步骤并成一行；点一下展开，再点一下收起。
            read_until(lambda current: "▸ Ran 2 commands" in current.text, "步骤并成一行")
            rows = screen.text.splitlines()
            folded = max(index for index, row in enumerate(rows) if "Ran 2 commands" in row)
            assert "$ printf" not in "\n".join(rows[folded:]), screen.text
            click = "".join(f"\x1b[<0;12;{folded + 1}{end}" for end in "Mm").encode()
            send(click)
            read_until(lambda current: "▾ Ran 2 commands" in current.text and "│ $ printf ready > parallel-a" in current.text, "步骤展开")
            time.sleep(0.6)  # 挨得太近会当成双击选词
            send(click)
            read_until(lambda current: "▾ Ran 2 commands" not in current.text, "步骤再次收起")

            # 改动直接列出来：新建的文件列开头，覆盖的列 diff。
            turn(b"diff smoke\r")
            expect("DIFF_COMPLETED")
            listed = [
                "Write notes.txt  +15", *(f"note {line}" for line in range(1, 11)), "… 5 more lines", "",
                "Write src/main.rs  +3 −1", "-1 fn main() {}", "+1 fn main() {", "+2     run();", "+3 }",
            ]
            rows = [row.lstrip(" │").rstrip() for row in screen.text.splitlines()]
            start = rows.index(listed[0])
            assert rows[start:start + len(listed)] == listed, screen.text

            system = server.requests[0]["messages"][0]
            prompt = system["content"]
            assert system["role"] == "system", system
            assert "GLOBAL" not in prompt, prompt
            # 项目 SYSTEM.md 是自定义 preamble：Pi 不再输出 <tools> 与 <rules>。
            assert "AGENTS-MARKER" in prompt, prompt
            assert "<tools>" not in prompt, prompt
            assert "<skills>" in prompt, prompt
            assert "<name>inspect</name>" in prompt, prompt
            assert str(skill_dir / "SKILL.md") in prompt, prompt
            assert "SKILL-BODY-MARKER" not in prompt, prompt
            order = [prompt.find(s) for s in ("PROJECT-SYSTEM-MARKER", "PROJECT-APPEND-MARKER", "<skills>", "<model>", "<cwd>")]
            assert -1 not in order and order == sorted(order), prompt

            # `!` 直接执行命令：命令与输出进入下一轮上下文。
            before = len(server.requests)
            start = screen.mark()
            send(b"!echo SMOKE_BASH_MARKER\r")
            expect("! echo SMOKE_BASH_MARKER", start)
            read_until(lambda current: "\n   SMOKE_BASH_MARKER" in current.text, "命令输出")
            assert len(server.requests) == before, "! 命令不应触发模型请求"
            turn(b"after bang\r")
            first = server.requests[before]
            bash_text = [m["content"] for m in first["messages"] if m["role"] == "user" and isinstance(m["content"], str)]
            assert any(text.startswith("Ran `echo SMOKE_BASH_MARKER`") for text in bash_text), bash_text
            assert any("```\nSMOKE_BASH_MARKER\n\n```" in text for text in bash_text), bash_text

            # `!!` 只显示，不进上下文。
            start = screen.mark()
            send(b"!!echo SMOKE_EXCLUDED_MARKER\r")
            expect("SMOKE_EXCLUDED_MARKER", start)
            before = len(server.requests)
            turn(b"after double bang\r")
            assert not any(
                "SMOKE_EXCLUDED_MARKER" in str(message.get("content"))
                for message in server.requests[before]["messages"]
            ), "!! 命令不应进入上下文"

            send(b"/motion\r")
            expect("动画已开启")
            server.slow_started.clear()
            start = screen.mark()
            before = len(server.requests)
            send(b"cancel slow request\r")
            read_until(lambda _: len(server.requests) >= before + 1, "慢请求收到")
            read_until(lambda _: server.slow_started.is_set(), "慢请求启动")
            spins = list("⠋⠙⠹⠸⠼⠴⠦⠧⠏")
            read_until(lambda current: current.distinct_drawn(spins, start) >= 2, "模型等待动画")
            cancellation_started = time.monotonic()
            send(b"\x1b")
            expect("● Cancelled", start)
            assert time.monotonic() - cancellation_started < 1.0, "协作式取消未在一秒内结束"
            models = turn(b"after slow cancel\r")
            assert models == ["smoke-model"] * len(models), models

            server.slow_started.clear()
            start = screen.mark()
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

            queue_start = len(server.requests)
            start = screen.mark()
            send(b"queue start\r")
            expect("QUEUE_TOOL_WAIT", start)
            assert len(server.requests) == queue_start + 1
            send(b"QUEUE_STEER\r")
            read_until(lambda current: re.search(r"↳ QUEUE_STEER +steering", current.text), "引导消息排队")
            send(b"QUEUE_FOLLOW\x1b[13;3u")  # Kitty Alt-Enter
            read_until(lambda current: re.search(r"↳ QUEUE_FOLLOW +follow-up", current.text), "后续消息排队")
            assert len(server.requests) == queue_start + 1, "queues must wait for the running tool"
            Path(workspace, "queue-release").touch()
            expect("QUEUE_FOLLOW_DONE", start)
            read_until(lambda _: len(server.requests) == queue_start + 4, "两类队列已送达")
            queued_requests = server.requests[queue_start:]
            def queued_users(request):
                return [m["content"] for m in request["messages"] if m["role"] == "user"]
            assert queued_users(queued_requests[1])[-1] == "QUEUE_STEER"
            assert "QUEUE_FOLLOW" not in queued_users(queued_requests[2])
            assert queued_requests[2]["messages"][-1]["tool_call_id"] == "queue-read"
            assert queued_users(queued_requests[3])[-1] == "QUEUE_FOLLOW"
            last_used[0] = len(server.requests) + 2
            expect_context()

            Path(workspace, "queue-release").unlink()
            start = screen.mark()
            send(b"queue abort\r")
            expect("QUEUE_ABORT_WAIT", start)
            send(b"RESTORE_STEER\rRESTORE_FOLLOW\x1b[13;3u")
            read_until(lambda current: re.search(r"↳ RESTORE_FOLLOW +follow-up", current.text), "两条消息排队")
            before_abort = len(server.requests)
            send(b"draft")
            send(b"\x1b")
            read_until(lambda current: "● Cancelled" in current.text and
                       "RESTORE_STEER" in current.text and
                       "RESTORE_FOLLOW" in current.text and
                       "↳ RESTORE_STEER" not in current.text,
                       "Esc 恢复两类队列到编辑器")
            assert len(server.requests) == before_abort, "Esc must not deliver queued messages"
            last_used[0] = len(server.requests) + 2 + (len("Tool execution cancelled.") + 3) // 4
            send(b"\x7f" * len("RESTORE_STEER\n\nRESTORE_FOLLOW\n\ndraft"))

            # 同 Pi：输入 /model 参数时实时补全；第一下 Enter 补全，第二下执行。
            start = screen.mark()
            send(b"/model bet")
            expect("beta-model-id", start)
            start = screen.mark()
            send(b"\r")
            expect("mock/beta-model-id", start)
            start = screen.mark()
            send(b"\r")
            active_model[0] = "beta-model-id"
            expect("Switched to Beta Mock", start)
            expect_context()  # 窗口切换，用量保留
            assert server.requests[-1]["model"] == "smoke-model"
            models = turn(b"after switch\r")
            assert models == ["beta-model-id"] * len(models), models

            # 同 Pi：Ctrl-P 下一个；Shift-Ctrl-P（kitty 协议编码）与 Alt-P 上一个。以请求里的 model 为准。
            cycles = ((b"\x10", "Alpha Mock", "alpha-model-id"),
                      (b"\x1b[112;6u", "Beta Mock", "beta-model-id"),
                      (b"\x1bp", "Alpha Mock", "alpha-model-id"))
            for keys, name, expected in cycles:
                start = screen.mark()
                send(keys)
                active_model[0] = expected
                expect(name, start)
                models = set(turn(b"cycle check\r"))
                assert models == {expected}, (keys, models)

            start = screen.mark()
            send(b"/compact preserve identifiers\r")
            expect("Compacted from", start)
            summary_request = server.requests[-1]
            assert any(
                message["role"] == "user"
                and "Additional focus: preserve identifiers" in (
                    message["content"] if isinstance(message["content"], str) else
                    "".join(block.get("text", "") for block in message["content"] if block.get("type") == "text")
                )
                for message in summary_request["messages"]
            ), summary_request["messages"]

            # /tree 回到旧用户消息，再 /fork 复制它之前的路径并保留源会话。
            start = screen.mark()
            send(b"/tree\r")
            expect("Session Tree", start)
            send(b"after switch")
            expect("Type to search: after switch", start)
            send(b"\r")
            expect("Navigated to selected point", start)
            expect("after switch", start)
            send(b"\x7f" * len("after switch"))
            start = screen.mark()
            send(b"/fork\r")
            expect("Fork from Message", start)
            send(b"after switch")
            expect("Type to search: after switch", start)
            send(b"\r")
            expect("Forked to new session", start)
            expect("after switch", start)
            send(b"\x7f" * len("after switch"))
            active_model[0] = "beta-model-id"
            models = turn(b"after fork\r")
            assert models == ["beta-model-id"] * len(models), models

            start = screen.mark()
            send(b"/new\r")
            expect("New session started", start)

            # `@` 补全文件后不留 `@`；Ctrl-G 把草稿交给外部编辑器再读回来。
            start = screen.mark()
            send(b"@main")
            expect("src/main.rs", start)
            send(b"\t")
            read_until(lambda current: " › src/main.rs" in current.text, "文件补全")
            send(b"\x07")
            read_until(lambda current: " › EDITED src/main.rs" in current.text, "外部编辑器改过的草稿")

            # 拖选文字后松开就复制：取启动头里 `AGENTS.md` 这一段。
            line = next(row for row in screen.text.splitlines() if "AGENTS.md" in row)
            row = screen.text.splitlines().index(line) + 1
            column = line.index("AGENTS.md") + 1
            for button, offset, final in ((0, 0, "M"), (32, 8, "M"), (0, 8, "m")):
                send(f"\x1b[<{button};{column + offset};{row}{final}".encode())
            copied = b"\x1b]52;c;" + base64.b64encode(b"AGENTS.md") + b"\x07"
            read_raw_until(lambda data: copied in data, "选中的文字写进剪贴板")
            expect("Copied!")
            send(b"\x03")

            start = screen.mark()
            send(b"\x0c")  # Ctrl-L 打开模型选择器
            expect("alpha-model-id (Alpha Mock) [mock]", start)
            send(b"\x1b")
            # 等它关上再按别的键：Esc 和下一个键一起被读到时，会当成 Alt 组合键。
            read_until(lambda current: "(Alpha Mock)" not in current.text, "模型选择器关闭")
            resize(master, 60, 18, screen)
            os.killpg(process.pid, signal.SIGWINCH)
            time.sleep(0.12)
            resize(master, 140, 42, screen)
            os.killpg(process.pid, signal.SIGWINCH)
            time.sleep(0.12)
            send(b"\x04")
            read_raw_until(lambda data: data.count(b"\x1b[?1049l") == 2, "退出全屏")
            assert process.wait(timeout=5) == 0
            assert b"\x1b[?1049h" in output
            assert b"\x1b[?2004h" in output and b"\x1b[?2004l" in output
            assert b"\x1b[?1000l" in output
            assert b"\x1b[>1u" in output and b"\x1b[<1u" in output
            assert f"\x1b]0;ahx - {Path(workspace).name}\x07".encode() in output, "终端标题"
            trust_file = Path(ahx_home, "trust.json")
            assert json.loads(trust_file.read_text()) == {os.path.realpath(workspace): True}
            assert trust_file.stat().st_mode & 0o777 == 0o600
            session_files = list(Path(ahx_home, "sessions").rglob("*.jsonl"))
            # Pi creates a session file only after its first conversational message; the final /new is empty.
            assert len(session_files) == 2, session_files
            sessions = [
                [json.loads(line) for line in path.read_text().splitlines()]
                for path in session_files
            ]
            for session_entries in sessions:
                assert session_entries[0]["type"] == "session"
                assert session_entries[0]["version"] == 3
                assert session_entries[1]["message"]["role"] == "system"
                assert any(
                    entry.get("type") == "message"
                    and entry.get("message", {}).get("role") in {"user", "assistant"}
                    for entry in session_entries
                ), session_entries
            forked_sessions = [session for session in sessions if "parentSession" in session[0]]
            assert len(forked_sessions) == 1, forked_sessions
            assert len(forked_sessions[0]) < max(len(session) for session in sessions if "parentSession" not in session[0])
            seen_ids = set()
            for entry in forked_sessions[0][1:]:
                parent = entry.get("parentId")
                assert parent is None or parent in seen_ids, (entry, seen_ids)
                seen_ids.add(entry["id"])
            assert not any(entry.get("message", {}).get("content") == "after switch" for entry in forked_sessions[0])
            assert any(
                entry.get("type") == "compaction"
                for session_entries in sessions
                for entry in session_entries
            ), "manual compaction should persist a checkpoint"
            bash_entries = [
                entry["message"]
                for session_entries in sessions
                for entry in session_entries[1:]
                if entry.get("message", {}).get("role") == "bashExecution"
            ]
            assert {message["command"] for message in bash_entries} >= {
                "echo SMOKE_BASH_MARKER", "echo SMOKE_EXCLUDED_MARKER"
            }, bash_entries
            assert {message["excludeFromContext"] for message in bash_entries} == {False, True}, bash_entries
            todo_panel_follows_the_session(launch + ["--no-session"], env)
            questions_wait_for_the_user(launch + ["--no-session"], env)
            goal_runs_until_it_is_met(launch + ["--no-session"], env)
            a_new_session_gets_a_name(launch + ["--no-session"], env)
            a_model_chosen_while_busy_waits(launch + ["--no-session"], env, server, workspace)
            switched_model_survives_restart(
                launch + ["--no-session"],
                [str(binary), "--workspace", workspace, "--no-motion", "--no-session"],
                env, server,
            )
            closing_terminal_ends_commands(launch + ["--no-session"], env, workspace)
            closing_terminal_ends_an_idle_session(launch + ["--no-session"], env)
            print("PASS: 信任对话框、步骤归并与点击展开、改动直接列出、会话落盘与压缩、并行工具调用与同文件写入串行、忙时引导/后续队列送达与Esc取回、会话树导航与 /fork 分叉、SYSTEM.md、/compact 指令压缩、/model 实时补全与切换、Ctrl-L/Ctrl-P 模型快捷键、全屏、快捷键列表、@ 文件补全、外部编辑器、拖选复制、多行粘贴、SSE、工具往返、! 与 !! 命令、动效、取消、缩放、终端恢复、todo 面板与压缩后补发、提问对话框、/goal 跑到达成、新会话自动起名和 /rename、忙时切换模型到下一轮生效、重启后沿用切换的模型、关闭终端时正常退出并结束命令")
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
