# toy-agent

一个使用 OpenAI Chat Completions 接口的命令行玩具 agent。默认启动交互式调试前端。目前没有任何生产价值。

客户端配置模板为 `config.example.json`。Debug 版本可复制模板并填入自己的配置：

```sh
mkdir -p .toy-agent
cp config.example.json .toy-agent/config.json
chmod 600 .toy-agent/config.json
```

API key 只从配置文件读取，`OPENAI_API_KEY` 不再生效。`OPENAI_MODEL` 和 `OPENAI_BASE_URL` 仍可覆盖文件中的对应字段。Debug 默认使用当前工作目录下的 `.toy-agent/config.json`，也可通过 `TOY_AGENT_CONFIG` 指定配置文件。

```sh
export OPENAI_MODEL=your-model
# 交互前端：工作目录默认为 /tmp
cargo run
# 指定工作目录；也可写成 --workspace /path/to/project
cargo run -- -C /path/to/project
# 单次调用、列出会话
cargo run -- -C /path/to/project chat my-session '你好'
cargo run -- list
```

交互界面在终端主屏幕中保留底部输入区和状态栏，提示符位于输入区上方；状态栏显示模型和当前状态，设置非空 `NO_COLOR` 可关闭颜色。对话使用终端原生滚动和文本选择；退出时恢复终端输入模式，对话留在终端中，不会还原启动前被清除的屏幕。模型回复通过 OpenAI 兼容 SSE 流逐步显示，并渲染 Markdown。Mermaid 支持常用的 `flowchart`/`graph` 节点与连线、`sequenceDiagram` 参与者与消息；不支持的语法显示原始图表源码，不会丢弃。

交互模式要求服务端支持 Chat Completions 的 `stream: true`。工具调用会显示在独立区块中；工作区内的 `read`、`edit` 通过 AI 审查后无需人工确认，工作区外的文件操作仍需人工批准。Bash 通过 AI 审查后优先使用 Landlock 限制文件写入，无需人工确认；无法启用限制时退回人工审批。`!` 命令直接在工作目录中运行本地 shell，不受工具审查或 Landlock 限制。

在交互界面输入 `/plan <目标>` 可基于当前会话生成两级计划，例如 `/plan 实现登录功能`。计划成功后保存到当前会话，使用 `/resume <会话 ID>` 可重新查看；规划只生成计划，不执行工具。

会话操作会对同一会话加锁；会话文件包含对话与工具输出，不应共享。每次工具调用先由 AI 审查角色使用当前模型独立审查（会额外调用模型并发送会话上下文）；审查失败或输出格式不合规则拒绝执行。AI 审查不能保证安全。`read` 读取文件；`edit` 要求旧文本恰好出现一次后替换，不创建新文件。工作区外的文件工具操作需人工审批，符号链接不会绕过工作区边界。

Linux Landlock 可用时，Bash 的文件内容写入、创建、删除和重命名被限制在工作区内；否则须先人工批准才会无沙箱执行。已有的工作区内硬链接可能与工作区外文件指向同一数据；Landlock 也不限制网络、进程操作，且不能阻止所有文件元数据修改（如 chmod、chown）。这不是完整安全沙箱。Bash 工具最长执行 120 秒，stdout 和 stderr 合计最多保留 1 MiB；超时会终止该进程组，超限输出会标记截断。

工作目录用于解析工具和 shell 的相对路径，不改变配置文件及会话目录的定位：相对路径仍基于启动命令时所在目录。默认 `/tmp` 可能包含其他应用的文件；如需缩小免确认范围，请用 `-C` 指定专用目录。无法安全确认路径位于工作区内时（例如不支持安全路径解析的系统），仍会请求人工确认。

Unix 下，新建会话目录和文件分别使用 `0700` 和 `0600`。现有目录或会话文件权限过宽时程序会拒绝访问；请确认目录和文件属于自己且没有硬链接后，将目录权限调整为 `0700`、会话文件调整为 `0600`。同一会话正在被其他进程使用时，新的对话请求会报锁冲突，不会覆盖正在进行的会话。

模型返回截断或非成功的结束状态时会报错，不会把不完整回答保存为最终回复。达到模型调用次数上限时，已完成的工具结果保留；恢复对话不会自动重放执行结果未知的工具调用。
