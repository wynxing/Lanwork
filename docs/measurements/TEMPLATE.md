# 测量记录

复制本文件再填写。空着的格子写「未测」。

技术验证里的测量只说明当时的场景。有测量记录后才写「已达到」。有效样本不足 100 的项标为未完成。偏离了协议的记录要写明偏离之处，不能作为「已达到」的依据。

禁止为了凑数字裁剪工作集。`lanwork-sample` 没有 `EmptyWorkingSet` 或缩小工作集的参数。

## 环境

这些字段是 [roadmap.md](roadmap.md)「技术验证」和 architecture.md「性能测量」都要求写入记录的。

| 字段 | 值 |
| --- | --- |
| 日期 | |
| commit | |
| 构建配置 | release 或 debug |
| Slint 精确版本 | |
| 渲染器 | 技术验证选定之前，写这次实际使用的渲染器。空窗口的默认 features 不代表已经选定 |
| 机器 | |
| Windows build | |
| GPU 与驱动 | |
| 数据规模 | 协议规模，或写明哪里偏离了 |

测量用数据目录通过环境变量 `LANWORK_DATA_DIR` 覆盖（见 architecture.md「数据」），指向 `lanwork-fixture --out <目录>` 打印的 `data_dir`。相对路径按当前工作目录补成绝对路径。这个目录必须和正式数据目录隔开，不能是 `%USERPROFILE%\Documents\Lanwork`，也不读取 `%USERPROFILE%\Documents\MayDolist`。

夹具不读 `LANWORK_DATA_DIR`，输出位置只由 `--out` 决定。空 Slint 窗口的 5 分钟采样也不设置这个变量。`data` 里的待办、便签和收纳 JSON 带 `schemaVersion` 1，字段与当前 `lanwork-core` 模型保持一致：时间戳为 UTC Unix 毫秒（固定为 `1767225600000`，即 `2026-01-01T00:00:00Z`），排序字段为 `order`，待办回收站来源清单字段为 `originListId`，收纳关联字段为 `todoIds`（空列表省略，不写旧版 `todoId`）。architecture.md 里的示例模型是 `ExampleDocument`，不是这批测量数据的模型。

应用索引通过环境变量 `LANWORK_EXTRA_SHORTCUT_DIR` 追加夹具打印的 `shortcuts_dir`（已在 `AppIndex::open_from_process`、`WindowsSources::read_start_menu` 和 `removal_io::machine_roots` 中接线，界面不暴露）。非 Windows 平台不枚举应用来源。Windows CI 自动校验见 `tools/fixture/tests/app_index_windows.rs`，但 **CI 枚举通过不等于 Windows 11 实机性能验收**；未做实机采样时对应性能项仍保持「未测」。

夹具与采样隔离要求：

- **不可搬移或混用 Linux 样本：** `shelves/*.json` 引用路径和 `.lnk` 目标路径绑定生成时的本机目录。Windows 测量必须在目标机器的短盘符临时目录现场重新生成，不得搬移或混用 Linux 样本。
- **隔离缓存与运行环境：** 同时隔离 `LOCALAPPDATA`（含 `apps.json` 缓存）、`USERPROFILE`、`LANWORK_DATA_DIR` 和 `LANWORK_EXTRA_SHORTCUT_DIR`，防止与正式目录或并发任务串数据。
- **等待首次索引完毕再采样：** 必须确认首次 `AppIndex` 全量重建结束后再开始热召回与结果延迟采样；冷启动与首次索引单独记录，不并入 P95。

兼容旧版夹具的回归校验见 `tools/fixture/tests/core_compat.rs`（`protocol_scale_fixture_loads_with_zero_quarantine` 标为 `#[ignore]`，需显式运行）。不要把夹具生成的大量数据提交进仓库。

## 技术验证

每个通过条件分别标「通过」「失败」或「未测」。只有全部条件都通过，这一项才算通过。

| 项 | 通过条件 | 结果 | 附带的测量 |
| --- | --- | --- | --- |
| 中文输入法 | 微软拼音能组合、上屏，候选窗贴在光标处 | | |
| 中文输入法 | 组合期间 Enter 不触发提交 | | |
| 背景 | 选定渲染器下，透明窗口加 DWM Acrylic 正确显示 | | |
| 背景 | 透明失败时能检测到并退回纯色 | | |
| 渲染器 | FemtoVG、Skia、软件渲染各有一个空面板和一个 200 行列表 | | Private Bytes、工作集、中文字形、二进制体积 |
| 外部拖放 | 从资源管理器拖入多个文件能拿到路径 | | |
| 外部拖放 | 拖出到资源管理器时只有复制和创建快捷方式 | | |
| 网址拖放 | 独立的最小程序从地址栏锁图标和页面链接取出网址（`CF_HTML`、`text/uri-list`、纯文本），不关闭、不移动浏览器标签 | | |
| Everything | 1.4 和 1.5 都能返回结果 | | |
| Everything | 能区分「未运行」和「未就绪」 | | |
| Windows Search | 只按文件名查询，正文命中不返回 | | 结果 P95、查询带来的 Private Bytes 增量 |
| 通知 | 到期通知能显示，点击后打开面板并定位该条 | | 安装版和便携版分开记 |
| 热角 | 光标移动 5 分钟、静止 5 分钟 | | CPU 占用、每秒唤醒次数 |
| 工具宿主 | 沙箱 Lua 5.4，没有 os、io、require 逃逸；单次回调 1 秒上限并带行号；timer.every 最短 30 秒 | | |
| 工具宿主 | 解析 TOML 清单；不认识的字段、组件或服务拒绝 | | |
| 工具宿主 | 悬浮窗外壳画出文本、按钮、计时和进度条 | | |
| 工具宿主 | 密钥原文不进入 Lua；HTTPS GET 只发往清单里的主机名 | | |
| 工具宿主 | Windows 11 桌面上，额度示例的悬浮窗能显示 | | |
| 工具宿主 | 凭据管理器界面。不在「工具宿主」通过标准里。保留条目的命令是 `lanwork --toolhost-cred`，界面待用户确认 | | |

渲染器、Windows Search 和热角使用本目录的采样与延迟汇总。原始 CSV、JSONL 和汇总 JSON 的路径写在「附带的测量」里。

## 性能测量

场景：固定数据为 5,000 个应用、10,000 条待办、1,000 篇约 2 KiB 的便签、20 个收纳分组共 1,000 条引用。预热搜索条，打开收纳标签，在搜索条里提交一次便签收集，并打开再关闭便签悬浮窗。然后收起全部窗口，连续采样 5 分钟。

Everything 客户端、Everything 服务、Windows Search 索引服务和安装程序单独记录，不计入 Lanwork 进程。随包的 Everything SDK DLL 加载在 Lanwork 进程内，计入。

| 项 | 目标 | 结果 | 有效样本数 | 是否足 100 | P95 | 被取代查询数 | 原始时间戳 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 进程 Private Bytes 峰值 | ≤ 100 MiB | | | | | | 同时记录工作集 |
| 热召回 | ≤ 100 ms | | | | | | |
| 应用、待办、便签结果 | ≤ 50 ms | | | | | | |
| Everything 就绪时的文件结果 | ≤ 150 ms | | | | | | |
| Windows Search 回退时的文件结果 | 只记录，不设目标 | | | | | | |
| 冷启动、首次索引 | 单独记录，不并入上面的 P95 | | | | | | |
| 收起后空闲 5 分钟 | 记录平均 CPU 和每秒唤醒次数 | | | | | | |
| 同时打开 5 个便签悬浮窗 | 单独记录 Private Bytes 增量 | | | | | | |
| 100 次呼出、查询、开关辅助窗口 | 记录 Private Bytes、USER、GDI 是否持续上升 | | | | | | |

口径，记录时不要改：

- 热召回：从进程收到热键消息，到搜索条第一次 `AfterRendering`。不含 DWM 合成到屏幕的时间。
- 结果延迟：从输入框文本变化（组合中的预编辑不算），到带同一查询序号的结果第一次 `AfterRendering`。文件结果包含 60ms 等待。
- 被新输入取代的查询不计入样本，单独记数量。预热排除。
- P95 取升序第 ⌈0.95 × N⌉ 个。每项至少 100 个有效样本。Everything 和 Windows Search 分开统计。
- 每秒唤醒次数：目标进程所有线程的 `\Thread(<进程名>*)\Context Switches/sec` 之和。采样器再按 PID 滤掉同名的其他进程。
- 平均 CPU 用 CSV 的 `cpu_time_100ns` 计算：（最后一行 − 第一行）÷ 这段墙钟时间。`cpu_percent` 是每个间隔的进程 CPU，分子是全部线程的 kernel+user，可以超过 100。架构没有规定百分比的分母，验收以累计 CPU 时间为主。

偏离协议：

（没有就写「无」。有的话，这份记录不能作为「已达到」的依据。）

## 实机

下面这项要在 Windows 11 桌面上做。仓库里的单元测试和 Windows CI 不能代替。没做之前保持未勾选，对应格子填「未测」。

- [ ] 对空 Slint 窗口采样 5 分钟，得到每一列都有值的 CSV。命令见 `tools/README.md`。
