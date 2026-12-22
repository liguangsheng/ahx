# 开发约定

功能和用法见 `README.md`，这里只记容易做错的地方。

## 分层

- `ahx-core` 只放对话循环自己用得到的东西。插件需要新能力时，先看 `ahx-host` 能不能在构造插件时交给它，不行再动 core。例如提问：通道在 `crates/ahx-question`，host 建好后一份给 ask 插件，一份给界面，core 不经手。
- `plugins/` 只放去掉后不影响基本使用的功能；读写文件、执行命令这类放 `crates/`。
- 插件只给内容，怎么画由界面决定，界面不认识具体的插件。工具调用要有自己的写法时，由插件提供 `ahx_view::ToolView`，在 `ahx-host` 的 `tool_view` 登记，不要在界面里按名字判断；状态栏标签和面板用 `LiveView`，同样由 host 交给界面。
- 工具要长时间等待时，自己响应 `ToolContext::cancellation_token`。中断后 Agent 最多再等 5 秒，工具不响应就会卡这么久。

## 对齐 Pi

- 行为、措辞和画面以本机安装的源码为准，不凭印象：Pi 在 `~/.pi/agent/install/releases/`，扩展在 `~/.pi/agent/npm/node_modules/`。
- 对照样本由 `scripts/pi_*_fixtures.mjs` 驱动 Pi 自己的组件生成，逐字、逐格比较；测试本身不依赖 Pi。有意不同的地方写进 `README.md`。
- 这几处与 Pi 不同，要保留：每轮结束的 `● Done` 一行、输入框上边线的转圈和耗时、页脚的完整路径、占八成高的会话树。

## 界面和设置

- 设置里写了却做不到的，启动时说清原因和改法，不要悄悄忽略。例如 `thinkingLevelMap` 的 `max` 曾被忽略：界面显示 `think:max`，发出去的却和 `high` 一样。
- 会接走按键的对话框，等用户停止打字再弹出。用输入法选字时程序收不到按键，停顿要留够，现在是 2 秒。
- 界面上少放说明性文字。

## 检查

- 提交前跑 `make verify`。
- 改了发给模型的内容，用模拟服务抓实际的请求体，与 Pi 发出的逐字段对照；只看界面显示不算确认。
- 改了界面，在真实终端里看一遍：窄窗口、展开和收起、忙时和空闲时。改动较大时多跑随机操作：`AHX_RANDOM_SEEDS=200 cargo test random_input`。
- 调用真实模型、修改 `~/.ahx/settings.json`、提交、`make install`，都先征得同意。
- 提交信息用中文：第一行写结果，正文列要点，最后一行写做过的验证。
