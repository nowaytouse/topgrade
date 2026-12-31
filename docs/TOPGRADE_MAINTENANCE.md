# 跨平台更新中心

| 平台 | 清单与更新 | 配置和记录 |
| --- | --- | --- |
| Apple Silicon macOS | 查看 Homebrew 已安装清单，审核后执行受控 Topgrade 步骤，其他步骤在终端预演 | 受管 profile 事务、引擎回退和 Studio 更新记录 |
| Linux | 在侧栏的更新中心读取标准位置的 Linuxbrew 本机清单，查看已安装版本、链接和固定状态 | 默认仍打开环境页，更新中心只提供已安装清单，维护命令在终端运行 |
| Windows | 读取 WinGet 匹配的已安装清单，为明确的社区源软件提供单包核对与升级命令 | 进入已有的系统配置、软件部署和维护审核，查看 Studio 部署记录 |

Windows 读取使用 WinGet 的版本化导出，可能访问已配置的源来匹配软件。清单显示导出范围和可获得的版本，升级可用性由终端的核对命令确定。只有官方社区源且 ID 唯一的行提供可复制命令。升级在终端处理，Studio 的部署记录涵盖由 Studio 执行的任务。Windows LTSC 2021 和 2024 仍按各自的目标和主机检查控制配置写入。 [WinGet 导出](https://learn.microsoft.com/en-us/windows/package-manager/winget/export) · [WinGet 核对与升级](https://learn.microsoft.com/en-us/windows/package-manager/winget/upgrade)

## 三平台维护路径

下表从 `e091285` 之后的改动中，按实际调用入口列出 78 项维护行为。其中 68 项在三个平台都有生产调用方（87.2%），5 项由两个平台共用，5 项在同一平台的多个入口间共用。`3ee3f64` 起的[六项 CLI 行为](#cli-共享维护逻辑)另列，均有三平台调用方，未重复计入这里的比例。

每行按主要行为计一次。同一个底层函数可以支撑不同的入口，例如 WinGet 依赖包暂存和 TLDR 页面解压。表中“三平台”指 Windows、macOS 和 Linux，含显式启用的功能。只编译或只运行测试的目标不计。这个比例只描述表中条目，不能推算代码量、功能对等程度或设备验收进度。

[CLI 的维护入口](../components/topgrade/src/maintenance.rs)负责申请锁，跨平台的 `@studio:` 维护任务由[任务分派](../components/topgrade/src/maintenance/profile.rs)验证设置和保存报告。[共享核心](../crates/studio-core/src/lib.rs)提供路径、网络、输入输出与子进程检查，[部署工具](../crates/studio-deployment/src/lib.rs)和[更新中心](../crates/studio-app/src/gui/updates.rs)分别接入实际操作与清单视图。[macOS 的 Studio 进程管理](../components/topgrade/src/studio.rs)及 [Windows](../components/topgrade/src/steps/os/windows.rs) 和 [Linux](../components/topgrade/src/steps/os/linux.rs) 的系统任务继续由本机适配器处理。

| 生产调用方 | 原先的差异 | 共用入口和实际行为 | 适配器保留的责任 | 回归检查 |
| --- | --- | --- | --- | --- |
| 三平台 | 原先只核对锁的最后一级目录，Linux 中间目录和配置的状态根目录仍可能重定向 | `studio_core::input::user_directory` 检查目录类型、链接以及 Unix 用户和模式。`output::user_directories` 在现有账户根目录下先检查全部相对路径，再按检查、必需或创建三种方式逐级处理。项目、技能、Nu、SQLite、Gradle、预览和配置共用这些判断。Mac CLI 与 Studio 复用 `locking::MAC_STATE` | Windows 沿用 ACL，Linux 仍按根文件系统区分容器，Mac 保留账户解析、日志私有性、活动事务和文件描述符协议。外部指定根目录检查本身和新建路径，未承诺锁住所有上级目录 | 两端在合成主目录验证正常与缺失目录、文件占用、状态根目录链接、应用目录链接和父目录回退。Linux 另查对其他用户可写的两级目录。Unix 安装和回滚复核模式与时间 |
| 三平台 | 维护报告会覆盖任务运行时新增或改写的文件，Windows 原有步骤另行判定部分成功 | 三平台命令与 Windows 原有配置经 `maintenance::profile::recorded` 先审核旧内容，再执行一次，最后使用 `Policy::Reviewed` 保存并读回。只有完整结果才会记录成功，报告冲突和任务失败都阻止自动重放 | 三平台命令保留嵌套结果，Windows 原有入口保留平铺状态、部分成功原因、目录和文件名，Rake 的两个报告仍相互独立。比较基于内容，不能阻止其他进程在最终检查后另行写入 | 两种格式的失败、部分完成、缺少结果字段、敏感子进程诊断、同长度内容变化。两端各九组 `topgrade -y` 离线场景，覆盖新建、替换、删除、并发失败、预演和占用 |
| Windows | 兼容安装曾通过 PATH 调用同名 WinGet，且把启动失败判为未安装 | `studio_core::process::spawn_guarded` 保持启动前取得的句柄到进程创建返回。`studio_platform::WinGetAlias` 供部署、清单读取、兼容安装共用，按字段验证 Windows AppExecLink v3 的家族、应用、位于 WindowsApps 的直接子包及目标路径 | WinGet 别名、已知目录和程序文件目录查询只在 Windows 使用。只有明确选择安装且确实没有别名时兼容入口才可引导。未知格式会停止。普通 Topgrade 的独立 CLI 路径策略保留 | 合成代理文件、畸形数据、越界版本、UTF-16 错误、截断、目录回退和同名文件。两端验证取消、启动失败、创建后及时释放句柄。Windows 另只读检查系统别名，不启动真实 WinGet |
| 三平台 | WinGet 兼容安装跟随任意跳转，按最小长度接受文件 | `studio_core::https` 为同步 CLI 和异步兼容安装统一构建 HTTPS 客户端，按精确域名核对每一跳，限制完整响应和流式字节数。公开读取重试共用传输故障分类。WinGet 和 PowerToys 共用 GitHub 文件身份检查 | WinGet 仅使用一个稳定版清单，核对两项大小、SHA-256、下载完成状态及安装后版本。保持 WinRT 和包部署的平台限制。PowerToys 必须有独立的发布说明摘要。无受信目标、验证失败或取消均不重试安装 | 官方发布清单的必要字段、缺少摘要、同名项、非正式发布、文件内容漂移、取消、版本读回不符、分段及过长响应 |
| 三平台 | WinGet 兼容安装原先将整个依赖 ZIP 交给外部 tar | `studio_core::archive` 在 CLI 和兼容安装间统一中央目录与文件头一致性、名称冲突、特殊文件、累计上限、CRC 和取消。WinGet 使用 `Workspace`，只生成直接位于 x64 下的包，逐个与 ZIP 内容校验并保留句柄 | Windows 的安装器负责包类型、规范路径转 file URI、MSIX 部署和版本检查。其他调用方保留实际的资源布局、权限和大小规则。Linux 对 WinGet 仅验证离线输入 | ZIP 路径和类型、CRC、流中取消、不同架构、重复路径、旧文件不覆盖、Unicode 及规范 Windows 路径。Windows 另检查包文件被占用期间不可替换 |
| 三平台 | CLI、兼容安装、编辑器、Mac 命令、依赖查询和 Gradle 验收各自轮询 | `studio_core::process::wait_child` 与 `wait_observed` 先检查退出，再处理取消和超时。进度回调失败时复查退出。最长休眠不越过剩余时限。兼容安装和部署用一个 `studio_platform::system_tool` 确定 Windows 系统程序 | 等待本身不发信号。Mac 保留进程组、worker 安全点、Ruby 事务转发与两阶段外层超时。Windows 保留定向进程树回收，其他直接进程只由所有者回收。Ollama 还需独立服务就绪探测 | 同一子进程依次经历取消、到期、诊断失败、正常退出和再次检查。两端用独立程序验证晚到的诊断、同时超时取消和输出回读，Windows 验证系统目录及无效路径 |
| macOS | 引擎安装器、CLI 与 Studio 各有一份收据结构与五项资产清单 | `studio_maintenance_protocol::EngineReceipt` 统一 v1 严格读取、64 KiB 上限、固定资产集合与来源验证。安装前和读回后验证同一结构。历史来源另调用 `valid_provenance`，无需历史版本仍在磁盘上。三平台的 Git 版本和配置摘要共用 `studio_core::revision` 的小写十六进制检查 | 受管安装目前仅支持 Mac。扩展属性读写、用户与权限检查、已安装文件摘要、早期交接点和回滚位置仍由对应适配器检查。Windows 和 Linux 运行协议测试，不声称安装了 Mac 引擎 | 旧收据格式往返、同名字段、短提交、异常组件编号、未知资产、错误版本、摘要大小写与长度、实际仓库清单中的五个配置来源 |
| 三平台 | Cursor 扩展失败以前在 Linux 上可能显示成功，其他编辑器只看退出码 | 三平台的八种编辑器通过 `editor_update::run` 实时转发原始字节，检查两路完整输出，识别换行、回车和带颜色的扩展失败。探测、更新、清理之间核对启动器身份，清理前拒绝大小写重名和已变化的清单。更新及其后的清理由 `run_package_batch` 统一阻止自动重放 | Cursor 单独识别精确的 Node 提示和 360 秒超时，Mac 保留 Cursor 进程组回收。其他直接进程只回收本次启动的子进程。各产品保留可用 profile、版本和目录差异。WSL 保持跳过 | 24 组 CLI 场景涵盖混合提示、失败后大量输出、65,536 字节边界、末尾无换行、伪前缀、无效 profile、非零退出、Unicode 及预演，Linux 另测版本探测后启动器被替换 |
| Windows、macOS | 事件、部署历史和两种恢复日志曾各自写入和截断尾行 | Windows 与 Mac 共用 `studio_core::json::{line,append_line}` 和 `output::create_log`，Windows 的两种恢复日志还共用 `complete_lines` 与 `resume_log`。写入前后核对实际长度与游标，持久化后才能继续。仅当已审查的完整文件含尾行逐字节一致，才允许截去未结束的记录 | Mac 维护事件读写共用 16 KiB 上限，滚动任务保留追加模式和线程锁。Windows 部署历史上限 32 MiB，注册表和电源各自验证事件顺序、认证字段和恢复动作。Linux 读取部署历史，写入和恢复限于模拟。新日志和恢复日志的写入者在 Windows 允许并发读取，在 Unix 另持文件锁 | 读者可见性、并发续写、同长替换、链接、超限、游标回退、只保留完整行、原格式回读和恢复后继续追加 |
| 三平台 | 配置审核、部署记录和升级清单过去可以解析出不同结果 | Studio 的编辑器、候选目录与审核共用 `request::parse_profile`。历史、pip、Scoop、Homebrew 和版本来源共用严格 JSON。旧版配置与账本通过 `output::publish` 比较原始字节后再写回 | Windows 的默认配置、注册表及启动要求保持独立。Mac 引擎与安装器共用一份经过来源检查的清单，安装收据再核对一次摘要。既有 HEAD 已链接检查在初次清单解析时完成。未启用未认证回滚 | 重复和转义字段、超限清单、重复或残缺标记、INI 重复、Cargo 合并后解析最终 TOML 并核对两个来源字段、备份保留原始换行、文件缺失与空文件、外部替换、兼容记录读回 |
| 三平台 | 清单中同名字段可能掩盖真实的升级或删除条件 | 三平台的 Typst、mise、Claude 插件、VS Code 过期目录共用 `studio_core::json` 的嵌套键检查、完整读取和受限输出。mise 先检查自更新能力，更新后整批校验环境。Claude 在同一个匿名文件句柄上读取大清单 | 保留 mise doctor 退出码 1 和老版本帮助探测。Windows 环境变量名不区分大小写，Unix 允许区分。WinGet 可连续输出多份 JSON，Scoop 仍按包名核对，Mac 的技能锁、项目策略、收据和恢复日志保留自己的字段、权限与大小限制 | 转义后同名键、重复目标、96 KiB 插件清单、超限清单、失败后禁止整轮自动重放。无效或跳转的过期清单不能删除目录 |
| Windows、macOS | KDE 候选文件和构建号曾用两套解析，Windows 不核对版本先后与提交关系 | `maintenance::krita` 解析官方渠道、文件、版本和提交编号。Mac 与 Windows 共用合并基点的严格 JSON 和提交关系判断。Windows 在已装版本与目标一致时不再查询提交关系，不下载 | 两个平台仍默认冻结。Mac 保留 DMG 的唯一时间戳、Git 历史复核、Qt、签名和收据交换。Windows 只接受一个 x64 安装包，使用 PE 版本、发布者和注册表。Linux 没有受管 KDE 安装器，只跑解析测试和冻结入口 | 混合渠道、伪属性、多个候选、重复字段、较短的回读编号、逆向或分叉历史、偏好备份及同名缓存变更 |
| 三平台 | 临时文件和小型响应分别处理下载失败 | `maintenance::https::copy_response` 以同一代码检查实际流和声明长度，发送下一块前检查取消。Rake 的 GET 与 Windows 预览资产共用有限重试 | 内存读取可放弃未完成的内容。Windows 安装文件开始写入后不再重试，安装期间保留只读句柄。GitHub API 返回无效清单时不会改用另一种解析来选择 PowerToys | 超长、截断、声明长度不符、签名拒绝、下载后替换、同名缓存不同内容及 Windows 文件写入互斥 |
| 三平台 | 预览下载检查每一跳，Helm 原先只检查最终主机 | 三平台 Helm 和 Mac 预览程序共用 `studio_core::network::trusted_https` 和 `checked_redirect`。每次只请求一个地址，仅允许 301、302、303、307、308 指向指定 HTTPS 主机，最多三次跳转。Helm 各跳共用 90 秒预算 | Helm 只允许 `charts.bitnami.com` 和 `repo.broadcom.com`。传输中断可交给原生 Helm，证书错误或越界跳转直接失败。Mac 保留独立的协议回退、握手次数和分包超时 | 官方转发只解析最终内容。越界、转回 HTTP、账号字段、循环、证书错误及跨两跳拒绝均不启动原生更新 |
| 三平台 | 公开响应的大小和完整性检查不一致 | `maintenance::https` 为三平台 Rake、Windows 和 Linux 的 npm 公告，以及 Windows 的 Neovim、Bun 和 Krita 资源清单检查 200 状态码、响应上限、声明长度和意外分段。公用客户端关闭隐式重试 | Rake 仅重试公开读取，公告 POST 不跟随跳转。Bun 校验和仅可转至 GitHub 指定资产域。Krita 画笔保留各来源的下载适配器。Gradle、预览、MAS 和插件在等待时响应取消，限次和退避时间由各渠道决定 | 拒绝部分内容、过大响应、伪成功重定向和重复键。取消后不发下一次请求 |
| 三平台 | 仅 Mac 受管配置校验 Helm 索引 | 三平台通过 `[helm] repository_native = true` 或 `@studio:helm` 进入 `helm::run_with_tools`。仅在官方 HTTPS 域名、受限下载、索引字节相等、Helm 解析通过且配置和缓存未变化时跳过该仓库。其他仓库仍交给 Helm | Mac 从受信目录解析工具并限制环境。Windows 和 Linux 使用所选 PATH，缺少 curl 时交给 Helm。自定义 updater 和原生核验互斥 | `tests/portable.rs` 检查相同与变化的索引、跳转、配置漂移、重名、重复键及预演 |
| 三平台 | 通用 Helm 以前只看退出码 | `helm::empty` 仅接受精确的无仓库诊断。`helm::verify_update` 识别退出码为零的失败提示。失败后禁止自动重放 | 普通入口仍只发一次更新命令，保留旧版空仓库的标准输出格式。受管入口保留严格的跳过判定 | 混合报错、非预期退出码、假成功及重试次数 |
| 三平台 | 严格 JSON、文件限制和摘要散落在各配置内 | `strict_json::decode` 校验 Helm、GitHub 技能和 mise 输入。`input::read_regular`、`bounded`、`sha256` 统一限长、稳定性和流式摘要，供 Helm、Windows 清单和 Mac 受管资产复用 | Unix 在打开时禁止跟随链接，检查文件标识和时间。Windows 检查重解析点并限制写入共享。Mac 保留所有者、权限和文件描述符检查 | 嵌套和转义重复键、限长、Unicode 文件名、摘要、Unix 链接和 FIFO |
| 三平台 | 调试信息、错误链和部署历史对敏感值的处理不一致 | `studio_core::diagnostics` 过滤 CLI 预演、参数、捕获失败、版本报告、Studio 后台错误和旧安装器诊断。已知敏感字段遮盖整段，记录参数时保持位置。GitHub CLI 技能、WinGet 查询和 WSL 共用退出状态与双流诊断处理。未换行的标准输出不会掩盖标准错误开头的敏感选项。旧历史先解析重启标志再过滤展示 | 子进程收到的参数、语言、终端原始流和 Mac 私有日志不变。只遮盖已知形式，不能识别任意脚本回显的秘密或脱离字段的截断值。不会重写过去的记录 | 真实 CLI 和合成命令检查连续敏感选项、ANSI 分隔字段、Unicode、版本报告及失败状态，检查无换行的合成输出、跨流敏感字段与 WSL UTF-16 文本。历史回放保留重启信息与原始文件 |
| 三平台 | 三种管道读取循环分别处理短读和中断 | `studio_core::process::drain_pipe` 遇到中断重试，超过保留上限后继续排空管道，报告其他读取故障 | CLI 与 Studio 探测每个流最多 1 MiB，超限失败。旧安装器保留末尾 512 KiB 并标记截断。Mac 监督进程每个流最多 8 MiB，故障立即通知监督进程，保留私有文件、同步和进程组取消 | 中断、部分读取后损坏、超量、尾部保留、双流和监督故障 |
| 三平台 | 多语言 TLDR 只在 Mac 上先检查候选缓存 | 内置 tldr → `tldr::update` 检查客户端声明的标准布局，复核配置和每种请求语言的非空页面。仅已知发布资产传输中断会回退至官方源码归档 | 其他布局仍交给客户端。Mac 和 Linux 通过各自的目录交换调用提交。Windows 先保留旧目录，失败时尝试恢复，发现上次备份则停止。Windows 不能保证切换瞬间始终有可读目录 | 缺失语言、配置变化、非法归档、回滚失败、预演和自定义目录 |
| 三平台 | 父进程的 Git 工作树可能改变探测和更新目标 | 三平台的 `git_repos`、项目索引、审核命令和辅助工具共用 `steps::git` 的仓库环境清单。预演转实读前和异步更新前都移除外部工作树、索引、对象库、配置注入和临时替换引用。单个运行时驱动并发子进程。远端检查失败时停止该仓库，拒绝零并发，其余仓库继续执行，最终报告第一个错误且不重放整组 | Windows SQLite 与 Mac 滚动任务使用相同规则。Mac SQLite 保留更严格的独立环境。传输协议白名单、系统及全局配置文件选择不变，用户自定义钩子不套用此规则 | Windows 和 Linux 上的 `cargo test -p topgrade --test project_cache` 用三个本地克隆检查预演、快进、无效远端、未选工作树和零并发。默认并发、单路和双路都须保留部分失败。审核副本内检查辅助命令环境 |
| 三平台 | 多个发布渠道自行排序，部分入口曾按清单或字符串顺序处理最高版本的冲突 | `studio_core::revision::Latest` 为 CPython、Docker、PowerToys、TourBox、Xcode 目录和已安装 Xcode 候选保留唯一最高项。共同的 `version_numbers` 接受合法的日历字段，严格的 Git 标签与 Rust 工具链仍用 `numeric_version` | 每个渠道决定可选平台、后缀、阶段、版本宽度和同一产物的定义。CPython 仍拒绝所有排名重复，PowerToys 的 API 仍拒绝同版本双资源。Mac 的包验签和 Xcode 选择逻辑独立 | 旧版本冲突、最高项冲突、重复链接、反序、前导零和越界。两端各用 12 组 `topgrade -y` 检查本地镜像清单、匿名凭据、摘要和补丁，保留禁用、仅检查与默认行为 |
| 三平台 | 同名标签的后一条记录可能覆盖前一条。前导零会让不同版本名参与相同的数字排序 | `studio_core::revision::tag_refs` 对整个标签列表检查对象、解引用和重复项，两种顺序一致。`numeric_version` 和 `stable_version` 由 Actions、上游检查和 WinGet 选择器调用 | Actions 允许轻量标签和三或四段版本，每个仓库最多取一次标签。Studio 上游需要标签对象和提交两者与固定值一致。WinGet 保留自己的资源与摘要核对 | 两端用真实本地 Git 仓库和两份工作流验证七种响应。重复、孤立、截断或固定值漂移均不调用修补工具。有效、反序和非规范版本输入只生成能通过 `git apply --check` 的待审补丁 |
| 三平台 | 部分安装和缓存路径允许相对地址，兼容安装还可能回退到当前目录 | `studio_core::input::configured_directory` 校验三平台 Studio 数据目录、编辑器配置、原生运行时目录和 CLI 的缓存根，`scoop_root` 复用给部署、兼容安装、滚动更新和 Nu 备用启动器。Windows 操作锁沿用原文件名并逐层检查目录 | Windows 保留受信的用户目录和注册表取值顺序，允许 Scoop 的版本链接。Linux 沿用 XDG 位置，macOS 沿用应用支持目录。项目内可相对的 uv 缓存仍按项目根计算 | 独立子进程核对历史和三种编辑器的拒绝路径。合成 Nu 检索检查命令行、插件清单、Unicode 目录及注册表内容，另检查 Windows 锁目录重定向 |
| 三平台 | 只凭文件时间和大小无法在 Windows 区分两个同样大小的副本。部分 CLI 适配器只读了限量字节，未再核对路径 | `studio_core::input::read_named`、`hash_snapshot` 和 `open_for_update` 将同一次打开的内容和路径一起检查。CLI、桌面端、运行收据、恢复记录及升级前证据共用这条路径。原地写入要求先检查再改动 | Windows 通过系统句柄查询卷号及文件编号，Unix 保留设备和 inode。Mac 的账户权限、包签名、公式语法、文件元数据和既有锁仍由各步骤负责。流式日志不要求文件长度保持不变 | 两个不同文件使用相同长度和修改时间，Windows 还设置相同创建时间。用真实 `devenv-studio migrate` 核对正确输入和两种损坏输入，错误时不生成报告 |
| Windows | WinGet 安装、维护和旧安装器各自检查包名。旧入口会把子串当作精确命中，列表失败也会继续安装 | `studio_core::winget` 统一精确查询与安装参数、正式退出码和已安装版本证据。`engine::detect`、旧安装器和 CLI 升级核验均调用它。旧安装器将诊断流与清单分开，单次写入后重新查询同一来源 | WinGet 与 Microsoft Store 只在 Windows 执行。系统别名、权限、协议、中止和退出后的重启要求留在执行端，WSL 继续要求纯数字版本。跨平台只共享无系统副作用的判断 | 两平台用同一合成清单覆盖中英文、ANSI、同前缀 ID、来源不匹配、截断输出、错误码及假成功，并验证写入次数和选项。未连接实际商店 |
| Windows | 兼容安装器曾把 `gitview` 识别成 `git`，部分命令只凭退出码确认安装。全局 npm 查询报错还会触发安装 | `studio_deployment::backup::installed_developer`、`installed_npm` 及 pip 元数据检查共用于部署和兼容流程，复用现有的备份与恢复解析器。每次写入后重新查询，最后再查之前的选择是否仍在。编辑器回读带版本的扩展 ID，Ollama 仅读取标准输出作为清单 | 兼容执行只在 Windows 开启，沿用已选镜像和程序发现。npm 前缀固定为 `%APPDATA%\npm`，通过子进程变量传递并禁用安装脚本，pip 拒绝活动的自定义解释器环境，新装时要求用户范围的 wheel。编辑器保留原已选扩展同步方式。清单证明存在，不证明可以启动 | 两平台合成 Cargo、uv、pip、npm、编辑器清单覆盖别名、重复、错误目录、项目可编辑安装、假成功和先前工具消失，外加离线真实命令验证。未对本机安装软件 |
| Windows | Scoop 兼容模式过去解析终端表格，查询失败可能重新引导或改动同名工具 | `backup::scoop::Inventory` 同时服务 Studio 精确恢复、备份和兼容安装。`selected` 检查 bucket 归属、同名冲突、保留及全局状态。首次部署复用 Git 来源执行器、取消检查、`Revision::full` 和 `Workspace`，只发布已核实的暂存仓库。`studio_core::output::move_exclusive` 与 CLI 共用系统级禁止覆盖的移动操作 | Scoop 只在 Windows 执行。兼容部署保留已选 Git 的先决条件，裸名称只解析成一个本地标准官方清单。安装前后查询 `export`，不导出配置。普通恢复仍不注册新来源。已安装的 PowerShell 入口从所选根目录读取 | 两平台验证错源、重名、残缺安装与重定向，使用本地 Git 验证标签和较新的分支。未运行下载脚本或安装实际软件 |
| 三平台 | 公共源查询沿用项目 Git 环境时，用户级 URL 重写能把官方标签查询重定向到其他仓库 | `studio_core::git` 区分所选仓库和公共来源。前者只去掉上层仓库与命令注入，后者只允许调用者也允许的 HTTPS。三平台项目审核、部署 Git 与 Cargo、Scoop 初始化、SQLite、Krita、设计工具缓存、LeanCTX 和官方标签读取使用同一规则 | 个人仓库保留凭据和全局设置。部署 Git 设置的读写保留指定全局文件。Homebrew 的 ExifTool 单进程重写保留专有逻辑 | 离线 `topgrade -y` 审核用真实 `git ls-remote --get-url` 复现全局重写，再验证协议限制、移动与截断标签、重复引用一次查询，以及候选补丁的 `git apply --check`。不访问远端也不改原项目 |
| 三平台 | 公共 GET 的阻塞和异步入口丢弃 Retry-After，Gradle 和预览下载各自处理临时状态 | `studio_core::https` 统一临时状态识别、秒数或 GMT 日期的最小等待时间、冲突响应拒绝。CLI、兼容安装器、Gradle 和预览下载调用同一校验。读取失败时只在已有时间预算内重试 | CLI 阻塞读取按第一轮一秒下限判断。异步 WinGet 依据当轮等待，Krita 元数据只允许三个网关状态。Gradle 保留断点和强校验，预览下载保留传输窗口与 HTTP/1.1 回退。普通 GET 仍不自动重试 429 | 合成状态、头部、截止时间、证书失败和中断测试。使用隔离配置的 `topgrade -y` 只读核验 Rake 元数据，不触发安装或网络访问 |
| 三平台 | Git 通配符会进入 `node_modules`、`target` 等依赖或构建目录，恢复收据校验可能重复计算同一路径 | `project_cache::skip_directory` 用于通配符、滚动依赖扫描与已跟踪路径检查。`git_records` 与 `new_git_path` 在项目树、依赖清单和恢复收据保留原始名称，拒绝截断、重复、路径归一化歧义 | 通配符中的字面目录段可明确选择生成目录，完整字面工作树保持原有行为。Windows 按 ASCII 忽略大小写。macOS 的滚动收据还检查改动类别、基线和指纹，通用项目审核保持只读 | 用无远端 Git 仓库和真实 `topgrade -y --dry-run --only git_repos` 核对四类通配符、三种显式选择、临时目录、同名近似项及缓存标记。另测重复记录与收据漏项 |
| Windows、Linux | 发布页曾取第一个摘要，.NET 恢复把不相关站点的成功响应视为渠道已恢复 | `studio_core::https::github_page_digests` 按仓库、标签、文件名和列表项边界绑定发布者的 SHA-256。与 JSON 资产入口共用规范摘要检查。GitHub 下载和 .NET 复查通过公用 HTTPS 客户端，防止隐式重试和转交来源网址 | Windows Neovim 仍验证运行时提交，Krita 维持冻结和双摘要，作者网站的笔刷保留独立 CDN 跳转。微软通道只发 HEAD，逐跳核对已识别的域名和唯一跳转地址，随后仍要复查更新器和清单。Linux Zed 核对官方标签与本机架构 | 离线发布页覆盖不同文件、同名条目、复制控件中的重复值、错标签、冲突、截断和跳转地址。三条公开的微软通道仅核对响应头，未下载或启动更新器 |
| macOS、Linux | Linux Zed 过去把安装脚本传给 shell，未验证安装结果。Mac Gradle 有独立的交换与回滚逻辑 | Linux `--only zed` 先确认标准独立版链接与本地版本，按稳定版或预览版锁定官方标签、架构、文件名和发布摘要。`maintenance::tar::inspect` 与 Mac 设计包共用路径与类型检查，`studio_core::archive::copy_exact` 同时用于三平台 ZIP。`state::publish_runtime` 与 Mac Gradle 共用目录身份、无覆盖移动、原子交换、复查和失败回滚 | Zed 只接受 x86_64 或 aarch64 对应的 Linux 原生程序。保留用户的链接与桌面项，新旧包在同一文件系统，稳定版和预览版互不转换。成功保留旧目录并打印位置。Gradle 仍核验 Java、运行时和启动器，设计包保留受管清单与大小上限 | 本地编译的合成应用验证错误摘要、暂存和实际安装版本不一致、保留原件及成功交换。拒绝链接、重复文件、跨渠道、截断与额外 gzip 数据。`topgrade -y --only zed --dry-run` 只报告当前渠道，不请求版本或安装软件 |
| 三平台 | Studio 的更新中心曾在 Linux 隐藏，Homebrew 入口仅支持 macOS，两个清单页各自管理过滤结果 | `brew_inventory::read_local` 在 Linux 和 macOS 共用本机运行时预检、只读参数、启动器身份复查及链接与版本校验，Mac 备份通过同一个 `run_list` 读取两类文本清单。WinGet 与 Homebrew 在 `presentation::InventoryList` 按原始索引筛选和呈现，刷新时清除旧选择并回到列表起点 | Linux 仅接受同一用户的 `$HOME/.linuxbrew` 或 `/home/linuxbrew/.linuxbrew`。macOS 校验登录账户，保留两种标准前缀。两者均需匹配的便携 Ruby 和支持 JSON 的 Homebrew 与 jq。Windows 的 `Workspace::for_export` 保持目录句柄，只移除指定普通文件，遇到额外文件时保留并报告。仍按来源判断可否生成命令，刷新失败保留只读旧清单。备份格式不变 | Linux 合成前缀验证参数、环境、运行时版本、取消与重定向拒绝。无窗口 egui 测试核对两种清单的可访问名称、过滤后索引与选中状态 |
| 三平台 | AI 预览环境原先只由 Windows 更新，并用一份可覆盖的文本清单恢复 | `maintenance::ai` 共用启动器核验、独立环境检查、单次解析、精确安装、CPU 探测和按原清单恢复。`studio_core::uv` 拒绝非固定版本、重复项目与源参数 | 仅显式 `@studio:ai_preview`，启动器由 Windows 的 `Scripts` 或 Unix 的 `bin` 定位。需要已有可运行的专用环境，保留各平台工具搜索与设置路径 | 版本和包名别名、备份冲突、增删及意外版本变化测试 |
| 三平台 | Windows 项目索引、审核补丁与 Mac 依赖计划原先分离 | `maintenance::dependencies` 共用文件分类、最外层根、工具发现、约束与命令选择。Mac 滚动任务执行该计划。project_plan 用同一算法预览兼容模式，project_indexes 核对完整提交 ID 和文件清单，project_review 生成可审核的 Cargo 和 Actions 补丁 | 三个命令只接受明确指定的 Git 仓库。预览只看受版本控制的配套文件，Mac 执行可保留本地忽略的锁文件。Windows 和 Linux 的 `rolling_projects` 是补丁审核，Mac 同名任务保留原有收据、约束和变更流程 | 独立 Git 仓库验证缓存、隐私路径、嵌套工作区、过时索引、补丁适用性、旧补丁保护及工作区不变 |
| 三平台 | Zig 清单与镜像判断原属 Mac 滚动任务 | `maintenance::zig` 解析 GitHub 候选，`maintenance::docker` 解析 FROM 与阶段别名、去重所需的规范引用、隔离匿名配置、区分短暂故障与拒绝访问、按选定的 SHA-256 读取和核对原始清单。项目预览显示数量，`project_review` 和 Mac 滚动任务调用同一解析器与注册表逻辑 | 项目审核只按原标签查询官方镜像。Mac 滚动任务可按现有策略滚动标签、使用非官方仓库认证和执行 Zig fetch，保留监督、写入和恢复收据 | 真实 Git 临时仓库与离线工具验证混合私有地址零查询、重复标签、摘要不符、空清单、拒绝、短暂故障、匿名环境和源文件不变 |
| 三平台 | Mac 运行时和项目分别校验 Gradle Nightly | `maintenance::gradle` 核对官方固定地址与 SHA-256 格式，拒绝多义属性、JSON 重复键及不完整报告。Mac 滚动任务和三平台 `project_review` 共用报告目标选择、版本目录核对、属性候选和受限文本变更 | 审核只接受明确配置的本地报告，按兼容模式选取同主版本 release。仅显式提供 Nightly 元数据时才提出 wrapper 属性变更。Mac 工作者仍负责生成真实报告、代理适配、下载和实际运行时验收 | 临时 Git 仓库验证完整提交、旧报告、未固定 wrapper、外部地址、共享变量、同名别名、重复键及预览不落盘 |
| 三平台 | Mac 的技能、Gradle 和项目更新分别探测本机代理 | `studio_core::network` 统一主机、端口、继承环境和已删除变量的解释，供 Studio 网络配置、部署进程、官方镜像匿名审核和 Gradle 适配器使用。直连判定只接受明确、无认证且全部不可用的本机路由 | 仅 Mac 原有流程进行本机连通性探测。混合代理、权限错误或无法判定的地址保持原路由。Gradle 保留 JVM 显式设置优先以及默认端口规则。Studio 手动配置仍必须指定 HTTP 端口 | IPv4、IPv6、认证、伪装域名、端口、不同大小写键、显式移除，以及真实 CLI 隔离子进程中的代理与凭据 |
| 三平台 | Ollama 通用步骤会为诊断再次拉取，Windows 配置另行判断 | `studio_core::ollama` 校验名称、去重和解析本地清单。`steps::ollama` 在写入前及每次成功或跳过后复查名称集合，变动立即停止。两种维护入口共用临时服务就绪、子进程回收和取消。输出按流实时转发，仅保留最后 16 KiB 诊断 | 通用入口继续警告并跳过缺失的远程清单。Windows 配置只连接本地 Scoop 服务，缺失仍为失败，检查模式不启动服务。同时启用时默认本机交给 Windows 配置，明确的远程目标仍由通用入口维护。扩展部署允许新增已选模型，回读该名称及默认标签。这里没有验证远程权重摘要 | `topgrade -y --only ollama` 合成程序，安装清单增删、重复名、无效选项、部分行、缺失、预演、取消、临时服务回收。Windows 另有独立回环端口和严格 API 响应测试 |
| 三平台 | CLI、macOS 属性列表和 GitHub 探测原来各自用管道或临时文件读取输出 | `studio_core::process::run_bounded` 同时读取两个流，每个流独立限长。默认关闭输入。项目复核把已打开的补丁传给 `git apply --check -`。macOS 的 Xcode 与预览工具用同一个 `plist_output` 把已检查的文件传给 plutil，读取前后复核身份。Scoop 查询历史也使用绝对 Git 路径和共享环境清理。维护、Windows 专属步骤和 Mac 滚动项目的报告共用 `profile::failure`，进程失败时只记录状态 | 直系进程预算按协议指定。技能清单与更新每个流 16 MiB，常规维护输出每个流 32 MiB。原有长时任务不新增时限。Mac 事务恢复期间的读回仍不中断，进程组、终端和锁描述符交接留给宿主 | 真实 Rust 子进程验证 Unicode 输入、超限、双流与超时。CLI 的技能清单、更新诊断和更新后读回均在 16 MiB 边界验证，项目复核继续使用本地 Git |
| 三平台 | uv 更新、部署、备份和兼容清单各有自己的解析 | `studio_core::uv` 统一解析工具版本和入口名称，按 Python 分发名合并大小写和连续的点、下划线、短横线。重复身份一律拒绝。CLI 的只读工具清单离线读取，写入失败后仍须复核清单才能重试 | CLI 必须收到明确的空清单消息。备份格式沿用原有版本语法。不同提供方保留各自的瞬时故障规则，`runner::transport_retry_blocked` 优先处理证书、授权、完整性和取消错误 | `topgrade -y --only uv` 本地替身，别名、越界入口、空清单、纪元版本、分散在两个输出流的超时与信任错误。Cargo 和镜像读取均覆盖混合错误 |
| 三平台 | Cargo 失败分类原属 Mac 运行器 | `cargo_failure` 和 `runner::retry_unchanged` 仅在瞬断后复查输入成功时重试同一命令一次。诊断不写入原始注册表错误 | Mac 校验活动工作树、快照和 Git 状态。审核副本还逐个核对源文件摘要及暂存目录 | 网络、证书、清单冲突、暂存副本变化、凭据过滤及实际调用次数 |
| 三平台 | 报告和待审收据各自写入 | `maintenance::state::publish` 在同目录同步候选文件，按写入策略发布并读回核对。新建的待审补丁和不可变收据禁止覆盖 | Unix 另同步父目录。Windows 沿用 NTFS 访问控制与重解析点检查。Mac 仍须通过私有目录和工作进程准入 | 替换与只创建、重定向、读回、Unicode 路径和故障恢复 |
| 三平台 | CLI 版本报告按平台分别解释首行 | `@studio:cli_versions` 和 Mac 受管诊断用 `maintenance::versions::reported` 检查退出码、标准输出和错误输出中的首个有效版本。版本报告和技能核验仅在解析时去掉颜色和进度控制符 | Windows 保留原有命令清单，Linux 复用该清单。Mac 命令行和 Studio 共用媒体工具、应用内 CLI 和 Homebrew 活动修订检查。命令行另查七个工具，JSON 保留原有版本字段，并在有活动修订时列出 `homebrew`。终端仍按原字节显示技能更新输出 | 标准错误中的版本、空值、非零退出、彩色多语言输出及带子命令的探测 |
| 三平台 | npm 审计校验强度不同 | `@studio:npm_bundled_security` 对 npm、undici、ip-address 的包名、语义版本、原始元数据摘要和公告范围进行核对。联网前后文件必须一致 | Windows 和 Linux 另查全局前缀与运行时，拒绝任何非空公告清单。Mac 未知树复用同一审核，受信任补丁树仍由其安装事务控制。固定 HTTPS 端点、禁止跳转和受限响应大小保持不变 | 使用合成公告验证范围和元数据漂移。实际命令行使用不一致的安装状态，在发出请求前停止 |
| 三平台 | 技能来源原先只在个别配置内检查 | skills 及本地包执行器验证 v3 锁文件，更新前按内容摘要保存原件，更新后复核已有来源、条目和根元数据。Windows 和 Linux 的 `@studio:skills_coverage` 复用 GitHub CLI 追踪清单 | `[skills] native = true` 在 Windows 和 Linux 要求本地 skills 及明确完成提示。Linux 覆盖率命令只读。Windows 沿用非检查模式下的受管更新。Mac 另有已审查来源、退役迁移、镜像同步和受保护的子进程凭据 | 退出成功却报错、来源变化、重复键、过期副本、已登记与未登记技能、预演、包执行器及调用次数 |
| 三平台 | 旧的覆盖检查会用其他项目的同名条目抵消未跟踪的本地副本 | `maintenance::skills::discovery` 限制 4096 行，拒绝控制字符、相对路径、回退路径和同一安装路径的多个身份。原生更新依据 `repository` 核验公开 GitHub 仓库 URL。Windows 和 Linux 的 `@studio:skills_coverage` 还比对安装位置和技能名 | Windows 比较时统一驱动器、UNC、大小写和斜线形式。Unix 按原路径核对。Mac 对没有 GitHub 来源的镜像、NPX 锁和本地副本保留专用所有权检查。兼容模式与显式自定义更新器不受原生路径规则影响 | 同名跨项目、固定条目、非法来源、变更前后清单、4096 和 4097 行、Windows 设备和规范路径别名 |
| 三平台 | GitHub 技能安装的验收 | `[github_cli] skills_native = true` 验证失败提示和已知技能的成功摘要。Windows 与 Linux 在更新前后核对完整的名称、安装路径、来源和固定状态集合。无可更新项则不启动更新器 | Mac 另核验上游提交、受管别名、安装树和所有者。Windows 与 Linux 的清单核对不证明下载内容与远端提交相同。自定义更新器仍单独运行 | 仅顺序改变、路径冲突、记录消失、来源或固定状态变化、更新未选中对象及失败不重放 |
| 三平台 | CLI、迁移、恢复和 Windows 导出各自维护文件标志 | 三平台共用 `studio_core::input`。`plan --profile`、`migrate`、旧部署请求、Topgrade 档案、偏好和网络配置使用限长快照，读前、读后比较打开的句柄与路径。WinGet 临时导出、Mac 引擎及 profile 也走相同的打开逻辑 | Unix 使用 libc 的禁止跟随链接和非阻塞标志。Windows 禁止重解析点，快照读取时禁止并发写和替换。Mac 额外检查规范路径、权限、归属和硬链接数。每个调用方继续负责它的上级目录规则 | `cargo test -p devenv-studio --test bounded_inputs` 的合成 HOME、中文路径、不覆盖旧报告、拒绝过大输入和链接，以及 `studio-core` 的句柄替换和并发写入测试 |
| 三平台 | 部署历史、恢复日志和运行中事件读法不同 | `Access::LiveLog` 允许追加，读取时依旧限长并拒绝链接和非普通文件。部署历史继续逐行限长，恢复日志仅接受经过验证的完整前缀 | 两种恢复日志保留各自的事件格式、鉴别规则、序号、恢复状态机和 Windows 写入范围。Mac 另外核验 Studio 日志权限、路径和事件身份 | 读中追加超限、半行、中断恢复、错序、截断、符号链接 |
| 三平台 | 多份 JSON 校验和外部摘要程序 | `studio_core::json` 在类型转换前拒绝任意深度的重复键，提供受限的类型化映射。迁移保留每个列表与对象 1024 项上限。CLI 及 Mac 引擎通过已打开的句柄计算指定长度的 SHA-256，摘要期间长度变化即失败 | 各自的配置结构、额外字段政策、安装回执、xattr 和包身份核对继续独立。互斥锁、目录、可变数据流和执行别名不按普通快照处理 | 转义键、嵌套对象、尾随值、项数边界、摘要长度及已知摘要 |
| 三平台 | 重新部署请求的文件检查不一致 | Cargo、mise、uv、Rustup、VS Code 扩展和 Git、编辑器配置档案调用 `studio_core::json::read`。三平台均可离线解析和校验，保留每种请求的容量、白名单与版本约束。实际编辑器设置保留 JSONC 注释、尾逗号和未选择键 | Scoop 与 npm 的请求来自已核对的清单。导入请求不构成执行许可。编辑器对应 Windows 的 APPDATA、Mac 的 Application Support 和 Linux 的 XDG_CONFIG_HOME | 转义重复设置、三种编辑器的隔离目录、保留未选择字段、仅记录选中值和四份历史文件 |
| 三平台 | 七种安装命令各自判定取消和退出状态 | `process::checked_step` 服务 Cargo、mise、npm、uv、Scoop、Rustup、VS Code 扩展。仅接受绝对路径，启动前后检查取消，超时、非零退出和取消均不能通过。已取消的操作不再启动额外进程。普通失败需要回查的路径只查询一次，清单不可读时保留未核实状态 | 三平台通过不同安装位置接入 Cargo、npm、VS Code、mise、uv 和 Rustup。Windows 独有 Scoop 的来源及安装方式。系统重启码和表示未安装的退出码仍由系统适配器解释 | 真子进程超时与收割、取消竞态、未获清单、失败后查到同版本和私密输出不进安装报错 |
| 三平台 | 不同提供方重复写入安装记录 | `environment::record_start` 依次持久化 `before.json` 与 `request.json`，`record_finish` 核对状态后发布 `result.json`。三平台 `studio_core::export_bytes` 对暂存及发布内容分别逐字节回读，禁止覆盖。mise 生成的清单和锁文件也核对字节。已有请求与完成字段保持版本 1 | Cargo 的 Git SHA、Rustup 编译器证明、mise 的平台锁、npm 前缀、Scoop 官方源和 VS Code 扩展身份仍由调用方核对。已有日志不授予执行或回滚权限 | 四个写入阶段分别失败、矛盾状态、原有 Rustup 字段、暂存和发布内容、旧文件保护 |
| 三平台 | Cargo、uv 清单和开发工具检测使用不同参数及身份解析规则 | 三平台从 `devenv-studio backup` 或桌面采集进入 `backup::collect → process::run_inventory → runtime`，统一程序身份、离线参数、受限环境、版本和重复项检查。Windows 部署检测和工具安装回读复用同样的命令与解析器。uv 仅在空输出、成功退出且匹配已知提示时允许非空诊断 | Windows 通过已知目录选择程序，Mac 保留受支持的安装路径，Linux 仅查标准位置。Windows 的映射目录不授予导入清单执行权限 | 独立账户 `backup`、`migrate`，Unicode 路径、空提示、混入诊断、缺失程序、异常来源和重复身份 |
| 三平台 | npm、VS Code 的清单、检测和安装回读原先使用不同参数及校验 | 三平台的桌面及 `devenv-studio backup` 共用 `npm_tools / vscode_tools → list_args → process::javascript_runner → parse_inventory`。Windows 部署检测与安装回读也走相同命令和解析器。运行前后核对程序和入口脚本，清除注入变量。npm 按前缀离线读取并拒绝重复键、链接和来源异常，VS Code 核对版本与不区分大小写的唯一身份 | Windows 使用已知目录和 npm 前缀本身。Mac 从 Homebrew 和 Applications 发现程序，Linux 查固定的用户及系统安装组合。Unix 的包根为前缀下的 lib。入口脚本检查不能证明整个依赖树可信 | 真实子进程核对环境、离线参数、中文路径、脚本替换、拒绝异常标准错误，Linux 旧版与新版清单分别验证 |
| 三平台 | Mac 和 Windows 备份对命令输出各自做相同判断 | `backup::capture::collect_command` 统一拒绝超时、取消、非零退出和异常标准错误，`finish` 汇总状态、补充不完整提示并统一校验。三平台可读取保存的清单 | Windows 保留 pip 隔离、Scoop 部分清单与第 2 版清单结构，Mac 保留 Homebrew 位置及第 1 版结构。Linux 第 1 版保留 Cargo 与 uv，第 2 版另含 npm 和 VS Code，不推断发行版或其他包管理器状态 | 提供方缺失、错误输出、清单截断、缺少项目、Scoop 部分结果和不支持的目标平台 |
| 三平台 | SQLite 的 CLI 与构建核验各用一套格式 | 三平台 `@studio:sqlite_verify` 通过 `maintenance::sqlite::verify_cli` 检查内存读写、快速完整性检查和准确的源码标识。受管构建另用 `sqlite::source::check` 复核官方来源、分支、工作区状态、完整提交和清单字节 | Windows 和 Linux 通过 PATH 选择工具。Mac 从受信位置选择。Windows 的 Visual Studio、DLL 与 Python 加载检查和 Mac 的 make、用户目录、Python 扩展及事务日志分别保留。Linux 不安装 SQLite | 预演无执行，错误固定值、日期、修改标记、额外输出、非零退出、来源替换及清单漂移均停止 |
| Windows、macOS | Krita 在 Windows 与 Mac 分别写恢复日志 | `studio_core::output::create_journal` 以私有暂存文件发布不可覆盖的日志。发布成功即交接恢复责任，随后同步并回读。`state::publish_with` 在改写时比对已审阅的原文 | Mac 按应用与收据身份判断交换和清理。Windows 在批量移动期间持有事务目录，分别检查资源、旧副本和日志，保留未知项和未核实的恢复现场。Linux 没有自动安装此渠道的入口 | 冲突、日志回读失败、旧副本被改写、暂存位置被占和空目录变化 |
| 三平台 | 应用和缓存多次实现禁止覆盖与交换目录 | `maintenance::state::move_exclusive` 保护 tealdeer、SQLite、LLVM 固定链接、Xcode、技能目录和 Windows 的 Krita 资源事务。`move_directory` 处理 tealdeer、Gradle、npm、Cursor 和 Krita 的目录发布 | Mac 调用 renamex_np，Linux 调用 renameat2。Windows 用 MoveFileW 禁止覆盖，单独维护可恢复的备份。各调用点继续验证签名、摘要或目录身份，保留原有同步和恢复规则 | 已占用的文件与目录、两端交换、安装漂移、失败回退、中断后拒绝再次覆盖 |
| 三平台 | 大版本确认曾读取无界文件，多个 Mac 维护步骤各自替换脚本和安装状态 | 三平台的 `breaking_changes` 限制确认文件为 1024 字节的普通文件，并用 `studio_core::output::publish` 比对原内容。上游状态也走此入口。Unix 的 `publish_unix` 在相同暂存和回读逻辑中检查模式位与需要还原的修改时间 | Mac 的 Gradle 启动器、项目依赖、技能、zvbi 和受管配置仍各自校验所有者、活动目录、备份或审批快照。时间和权限按 Unix 语义处理，未改动 Windows ACL。多文件事务仍由原调用者管理 | 两端的预演、首次记录、当前版本、错误版本、超限、链接、悬空链接和目录冲突。另用 Unix 合成主目录验证配置安装、来源漂移、精确回滚和私有状态文件 |
| 三平台 | 多套文件写入逻辑各自处理暂存、核对与清理 | 三平台 `studio_core::output::publish` 服务 CLI 状态、报告、Studio 导出、Topgrade 归档、偏好、网络、编辑器、mise 和旧版配置备份。先在同一目录写入并同步，关闭写入句柄，核对文件身份、链接数与内容，发布后再次核对。已审阅的文档在提交前比对原始字节，创建与导出均禁止覆盖 | Unix 新文件使用 0600 并同步目录。Windows 保留继承的 ACL，使用卷与文件编号识别被换掉的暂存文件。导出仍需硬链接。Mac 保留带有权限、时间、目录移交或特殊文件名的恢复协议，Windows 保留驱动检查的文本格式。字节复核与替换间仍有极短的并发窗口，调用方的维护锁与写锁继续生效 | 两个 CLI 同时导出只有一方成功，取消、同长度替换、额外硬链接、原地改写、外部编辑、文件已存在及逐字节回读 |
| 三平台 | tealdeer、Gradle、TourBox、Krita 和 Scoop 各自读取 ZIP | `maintenance::archive` 核对目录与本地头、同名及大小写冲突、相对路径、普通文件与目录类型、实际大小及 CRC。共享 `input::portable_component` 阻止设备别名和保留字符进入多平台存档、页面、驱动清单或 Krita 包。tealdeer 额外检查不同源目录映射到同一页面的冲突 | Windows 仍先核对 Bun 外层摘要，也验证 Krita 的来源、资源和模块。Mac 独立核对 Gradle 的发行根目录和权限，以及 TourBox 的唯一 PKG、签名和已安装载荷。各自保留数量和容量上限。仅扫描名称的检查不解压内容 | 合成 CLI 通过备用下载路径读入双语包，拒绝链接许可证及别名覆盖。另查特殊类型、冲突、损坏 CRC 和累计长度 |
| 三平台 | 管理工具与配置核验分开读取同一文件 | `studio_core::input::hash_snapshot` 同时核对打开的句柄、长度和路径。驱动、SDK、缓存与 Python 注册读取有明确边界。`runner::retry_after` 在退避或联网探测前后和重新核对输入后检查取消 | Windows 的 .NET 工具仍须微软签名，且只对确切的临时错误探测官方渠道，安装程序和清单字节未变时最多重试一次。Mac 引擎保留所有权、模式和清单来源约束。Linux 和 Mac 只测试 .NET 清单与重试决策 | 同长度替换、管理器或清单漂移、重复键、超限、配置编码、通道错误和不可达分支 |
| 三平台 | Studio 与命令行各自收集子进程输出 | `studio_core::process::run` 同时读取两条管道，各限 1 MiB，检查取消和超时并回收直接子进程。Studio 继续处理文本编码，CLI 保留原始字节。CLI 版本和 SQLite 查询上限为 30 秒，Nu 每一步上限为 45 秒 | Mac 的后台工作进程组、继承描述符和日志协议仍由监督进程管理。Windows 保留隐藏窗口和平台专属退出码。子进程退出后若后代保持管道超过两秒，操作返回未完整捕获的错误 | 取消前不启动、超时和取消后回收、超量输出、读取失败、非零退出、Unicode 路径与双流版本 |
| 三平台 | 原来仅在 Mac 和 Windows 调用 Rustup、uv 和 mise 重部署 | 三平台工具面板通过同一维护锁、部署配置和 `process::runtime` 执行清单、请求、回读。运行期间持有程序文件并在每次启动前后检查其身份。uv 在安装失败后只追加一次离线清单读取，取消后不再调用，复查结果不改变失败状态。Rustup 同时核对默认工具链和编译器主机。mise 安装前后复核生成的清单、锁文件及证据副本 | Linux 在现有标准目录找程序。Windows 保留 Known Folders 与 WinGet。Mac 保留 Homebrew 路径。具体 ABI 和锁文件目标留在工具适配器 | 隔离账户中的真实子进程、请求与终态文件、已满足版本跳过、主机不符、非目标平台、清单改写、空锁、锁被替换、待清理版本 |
| 三平台 | Cargo 部署重复编译 HEAD，安装回读只核对版本 | 三平台从环境配置页进入 `cargo_tools::configure → run_recorded`，与 CLI 共用 `studio_core::revision::Revision`。每次每个上游解析一次，先记录再使用固定提交。完整来源、版本、清单、安装记录和非空程序同时匹配才跳过固定目标。Windows 逐项任务共用 Cargo 参数和清单解析 | Git 和 Cargo 位置由各系统决定，安装脚本不受沙箱保护。旧 Windows 部署任务不引入新的 HEAD 操作 | 真实 Cargo 离线列出合成安装记录。三平台子进程夹具检查相同提交、同版本切换来源、短提交相同而完整提交不同、重复响应、取消和临时目录清理 |
| 三平台 | Linux 的 Git 配置面板无法执行读取或应用 | 三平台从 Git 配置页进入 `git_config::capture / apply`。共用程序身份核对，临时工作目录，全局九项白名单，忽略 include，用 `--get-all` 拒绝重复值。写前核对用户刚才审核的值，逐项写入，失败立即停止。普通失败回读一次，取消后不再启动 Git | Git 安装位置和 Studio 历史目录由系统决定。允许 Git 配置使用 PATH 里的程序。配置位置须为绝对路径，Windows 拒绝可能被 Git 误判为空文件的设备路径。Cargo 安装沿用标准位置限制，禁用用户 Git 配置 | 真实 Git 在临时账户中对比、应用、重复执行、拒绝过期与重复值，保留未选项和另一份对照文件。合成子进程在写入时触发取消 |
| 三平台 | 安装失败后可能再次覆盖首份回读 | Cargo、uv、npm、VS Code 和 Scoop 共用 `environment::post_inventory`，一次回读同时用于验收和证据。保留安装错误、版本冲突和取消状态，结果不匹配时不再探测 | Cargo 核对完整来源，uv 规范化名称，npm 核对前缀与精确版本，VS Code 身份不区分大小写，Scoop 保留官方 bucket 白名单 | 状态漂移、失败后出现目标版本、取消、回读失败和每条路径的进程计数 |
| 三平台 | npm 和 VS Code 恢复只接入了 Mac | 三平台由 `selected_packages → configure → javascript_runner → run_recorded` 进入相同的本机流程。npm 全部标签仅解析一遍，记录后安装精确版本。VS Code 精确版本跳过重复安装，滚动请求只报告实测值 | 必须先在本平台审核完整、已保存的来源。Windows 另有独立可信目录任务。npm 使用当前网络方案，Marketplace 保留编辑器自身策略。包管理器内部依赖和扩展执行权限不能由前端保证 | 三平台共用子进程夹具。Linux 通过标准目录进入公开接口。重复安装、标签二义性、保存目标失败、错误版本、部分失败和取消 |
| 三平台 | 保存清单的复查曾散落在多个界面 | `BackupUiState::saved` 只接受审核后未改变的文档，跨平台迁移使用相同内存快照。Cargo、Homebrew、Scoop、npm 和 VS Code 部署再经 `local_snapshot` 检查当前系统 | 每个来源保留原有候选和审核条件。切换清单后清除 Cargo 的确认，保留工具草稿 | 载入失败、文件替换、异平台清单和任务忙碌 |
| 三平台 | 临时安装目录清理只看目录名 | `studio_core::output::Workspace` 建立私有临时目录，保存目录句柄。mise 和 Cargo 在每次启动及清理前复查。名称被重新占用时保留现场 | Unix 核对设备号、inode 和权限，Windows 核对卷和文件编号，拒绝重解析点 | 替换目录中的标记在显式清理和析构后都保留 |
| 三平台 | 部署、Nu 和预览版原先独立检查可执行文件 | `studio_core::input::SelectedFile` 持有已选文件，比较句柄、原路径和规范路径。部署器、npm 与 VS Code 的脚本、Nu 和五个捆绑插件以及 Python 清单共用检查 | 部署器检查解释器及入口文件，不声称锁定所有传递依赖。Nu 与脚本入口拒绝末端链接，允许链接的执行程序须保持目标和文件名一致。Unix 检查所有权、执行权限和写入权限，Windows 限制共享写入和替换 | 运行时替换、同内容不同文件、链接改名、脚本和插件替换均有独立检查 |
| 三平台 | Rake 来源和安装验证仅用于 Windows | `@studio:rake` 和 `windows_rake` 通过 `maintenance::rake::update` 固定 Ruby、来源、版本、下载地址与 SHA-256。只重试短暂失败的公开读取，安装只能执行一次，之后复核归档与运行版本 | 两个 Windows 入口共用步骤锁，保留原有安装位置。Unix 限于用户目录。指定本地清单强制只读，已有的通用 Gem 步骤仍独立 | 非官方源、撤回版本、重复键、降级、散列错误、下载期间漂移、换包、失败后重放以及安装后版本不符 |
| 三平台 | 仅 Windows 按版本选择 CPython 预览版 | 三平台的 `@studio:python_preview` 和 Windows 原有入口调用 `maintenance::python::catalog`，只读取内置清单，严格核对版本顺序、系统、架构、libc、发布批次、下载地址和唯一身份 | 新入口只出报告。原有 `windows_python_preview` 仍只管理 Windows x64 的默认解释器和注册表。防止把同版正式版换回候选版。安装前如清单、运行时或注册状态变化则停止 | 合成 Windows x64、macOS arm64、Linux GNU 与 musl 清单，拒绝同名歧义、伪造来源及跨平台文件，验证预演没有子进程 |
| 三平台 | 仅 Windows 管理 Nu 捆绑插件 | 三平台 `@studio:nushell_plugins` 与原有 Windows 入口共用 `maintenance::nushell::run`。选择当前 Nu，通过其元数据定位同目录的五个插件，只对副本调用 `plugin add`。验证版本、二进制路径、其余注册项及原始字节，保存原件后发布，再由 Nu 复核 | Windows 沿用现有报告和互斥路径，支持 Scoop 后备位置。Linux 解析 PATH，Mac 使用已批准的工具位置和账户目录。Unix 额外检查程序所有者和权限。只维护已安装且包含完整插件集的发行版 | 预演、仅检查、首次创建、重复执行、非捆绑插件丢失、路径不一致、外部改动、重复名称、异常诊断和超量输出 |

### 仍由平台负责的操作

- Windows 的四项是 WinGet 执行别名、WinGet 的命令与结果、兼容安装的开发工具回读和 Scoop 安装清单。别名依赖 AppExecLink，安装依赖 Windows 包身份、存储位置与源。注册表、LTSC 主机判断、驱动、服务、电源与恢复鉴别也须在 Windows 核验。其他平台可以读取和预览计划。
- macOS 的引擎收据由安装器、CLI 和 Studio 共同消费。账户、扩展属性、描述符交接、受监督进程组、Homebrew HEAD 与 ABI 修复、MAS、Xcode 及应用代码签名都要使用本机能力。通用下载、版本比较、回读与文件发布继续调用共用代码。
- 两个平台共用的五项分别是 Windows 与 macOS 的 JSONL 追加、KDE 候选识别和 Krita 日志发布，Windows 与 Linux 的 GitHub 发布页摘要，以及 macOS 与 Linux 的目录交换与回滚。Linux 能读部署历史，实际维护报告使用单个 JSON 文档。Windows 的目录发布缺少相同的原子交换语义，保持原有的备份与恢复机制。
- Linux 保留各发行版的包管理、Toolbx 的根文件系统识别和 Zed 的 ELF 与链接布局。更新中心的列表状态也用于 Windows 的 WinGet 和 macOS 的 Homebrew，Linux 仍从环境页启动。只读清单无法证明软件存在更新。

### 在 Linux 预演独立版 Zed

在合成主目录中使用 `topgrade -y --only zed --dry-run` 可核对稳定版或预览版的本机启动器和版本。预演不会下载发行包。正式运行还会核对同一个官方标签、架构和 SHA-256，首次启动候选程序前先检查归档。启用后如读回失败，且目录身份仍然一致，则恢复原安装。如果另一个进程替换了目录，保留现场并报告错误。成功后保留旧目录并输出位置。此路径不安装缺失的 Zed，不改动桌面项或启动链接。

### CLI 与桌面端的互斥范围

`studio_core::locking::maintenance` 为 CLI 和桌面工作线程取得同名的 `maintenance.lock`。Windows 位于 `%LOCALAPPDATA%\Topgrade`，Linux 位于 `$XDG_STATE_HOME/topgrade/<设备号>-<inode>`，未设置时使用 `$HOME/.local/state`。Linux 从当前根目录取标识，共用 HOME 的容器可以独立运行，`TOPGRADE_PREFIX` 不参与授权。Mac 沿用受信账户的 `Library/Application Support/LTSC Studio`、待恢复状态检查和有意传给 worker 的文件描述符。

- CLI 在预命令前取得锁，覆盖到后置命令结束。桌面端重新部署工具、写入 Git 和编辑器配置前也先取得锁。Scoop 走同一工作线程。Windows 执行部署计划时先取维护锁，再取与系统配置和恢复共用的 `mutation.lock`。只读清单不取写锁。
- `lock_empty` 不截断已有文件。只接受普通单链接空文件，打开前、打开后和持锁后均核对身份。Windows 拒绝重解析点并限制删除共享，权限继承自所在目录。Unix 要求本人所有，目录不可由其他账户写入。Mac 旧预览、Gradle 和设计工具的空锁允许其他账户只读，安装器和引擎的私有状态锁保留已有内容。
- tealdeer 在 Unix 锁住缓存目录。Mac 技能清单用已打开并核验的 JSON 文件描述符，worker 必须验证继承的锁。它们无需再次按路径打开空文件。
- `tests/portable.rs` 用独立 CLI 进程核对拒绝发生在预命令之前，释放后只执行一次。`gui::updates` 在隔离账户中检查桌面写入、取消、竞争和释放。状态锁的内容、权限、硬链接、非空文件和目录分别有回归检查。

### 核对 Rake 来源和安装结果

在 `[commands]` 下配置 `rake_review = "@studio:rake"`。已用 `windows_rake` 的 Windows 配置只需保留原有入口。先用 `--dry-run` 检验配置，再通过维护文件中的 `check_only = true` 查询 RubyGems.org 并生成报告。需已安装稳定版 Rake，且 RubyGems 仅配置官方源。运行 Ruby 时去掉 `RUBYOPT`、`RUBYLIB`、`RUBYGEMS_GEMDEPS` 和 `BUNDLE_GEMFILE`。

仅在使用新入口时，可以在维护文件中指定绝对路径 `rake_release`，内容为 RubyGems.org 的 Rake 发布 JSON，最大 128 KiB。命令只读取当前 Ruby 和本地元数据，不下载或安装。报告 `rake_profile-latest.json` 中的 `ReviewOnly` 仅代表离线核对，无法证明本地 JSON 来自官方或存在匹配的归档。

没有本地清单且关闭只读模式时，若官方有更高的稳定版本，才会下载选定的包。命令在私有目录核对 SHA-256 和当前版本，使用同一 Ruby 以 `--norc --local --no-document` 安装，Unix 另加 `--user-install`。安装退出后复核同一个文件和运行版本。失败后请查看当前状态，命令不会自动重复安装或回滚。

### 核对 uv 内置的 Python 预览版

在 `[commands]` 下显式配置 `python_target = "@studio:python_preview"`。命令通过 `uv python list --only-downloads --all-versions --show-urls --output-format json --no-config --offline` 查当前系统可用的默认 CPython 预览版。报告 `python_preview-latest.json` 的 `CatalogOnly` 仅表示选出目标，不会安装解释器、创建启动器或改写注册表。不同版本的 uv 内置清单可能不同。Windows 管理路径遇到自定义下载清单、镜像或不安全主机配置时会在写入前停止。

### 验证 Nushell 捆绑插件

在 `[commands]` 下显式配置 `nu_plugins = "@studio:nushell_plugins"`。已选择 `windows_nushell_plugins` 时只需保留原有入口。运行前可先用 `--dry-run` 确认选择，或在维护配置中设置 `check_only = true` 只核对注册。只读检查发现缺项时会失败。

目标是当前安装的 Nu 版本，包含 Nightly 版本号。`polars`、`formats`、`gstat`、`query` 和 `inc` 必须与 Nu 位于同一目录。命令加上 `--no-config-file --no-history`，不下载或升级程序。旧的 `plugin.msgpackz` 保存在维护状态目录的 `nushell-backups/<SHA-256>.msgpackz`。失败时请先核对现有文件和备份，本任务不会自动重试。

### 验证当前 SQLite

在 Topgrade 配置的 `[commands]` 中增加 `sqlite_check = "@studio:sqlite_verify"`。这个任务禁用用户初始化文件，只在内存中创建数据库，将结果写到 `sqlite_verify-latest.json`，不连接仓库。可在维护配置顶层为 `sqlite_source` 指定 64 个小写十六进制字符，固定预期的 Fossil 标识。未指定时报告中的 `pinned` 为 false，只说明运行时检查和标识格式通过。追加或带修改标记的源码标识会被拒绝。

Windows 的 `@studio:sqlite_trunk` 在独立目录按本次选中的完整提交构建。替换前重查原安装，替换后按候选记录核对 CLI 和 DLL。发现 `.sqlite-pending` 时先检查保留的旧安装，程序不会自动重试。新安装未通过验收时，保留 `failed-sqlite-*` 目录并尝试恢复原安装。

### 项目预览和审核

在 Topgrade 配置中显式选用以下命令。预览不会启动包管理器。审核会在临时副本执行工具，可能联网，不会向项目写入补丁。存在待审补丁时任务报告部分完成，避免下次覆盖。

```toml
[commands]
dependencies = "@studio:project_plan"
index = "@studio:project_indexes"
review = "@studio:project_review"
```

项目列表放在维护设置中。Windows 沿用 `%LOCALAPPDATA%\Topgrade\windows-maintenance.toml`，Linux 使用 `$XDG_CONFIG_HOME/topgrade/maintenance.toml`（默认 `~/.config/topgrade/maintenance.toml`），macOS 使用账户主目录下的 `.config/topgrade/maintenance.toml`。项目名必须唯一，使用受信任的绝对路径。`report_dir` 可指定绝对报告目录。只核对已有索引、禁止落盘补丁时设 `check_only = true`，运行报告仍会写入。Windows 原有检查开关同样生效。

```toml
projects = ["/absolute/path/to/trusted/checkout"]
check_only = true
```

预览会统计受跟踪的 Zig 清单中可识别的 GitHub 依赖和其他 URL，以及 Dockerfile 中去重的官方镜像标签与未解析项，不在报告中展示这些地址。它不会运行构建脚本。

可在维护设置顶层增加 `review_official_images = true`，默认关闭。审核会使用本地 `crane` 匿名查询 Docker Hub 官方 library 镜像，在同一项目内每个规范标签只选择一次摘要。短暂连接故障最多尝试三次。清单内容必须匹配摘要并含有可用镜像。仅有摘要的引用、外部镜像、动态表达式、heredoc 或检测到敏感字段时停止镜像审核。审核不拉取镜像层，不运行 Docker，也不写入源项目。`check_only` 仍会查询清单并报告待审差异。关闭检查模式才会发布已通过 `git apply --check` 的补丁。Cargo 与 pinact 也必须通过暂存文件变更范围检查。

如需同时审核较新的镜像标签，在同一维护设置中同时设置 `review_official_images = true` 和 `review_newer_image_tags = true`。只有前者时保留当前标签。两者都开启时，`@studio:project_review` 对数字开头或带 `v` 前缀的标签调用 `crane ls`，在相同前缀和后缀内按数字选择较新项，可能跨主版本。若最高版本对应两个不同标签，停止并提示冲突。日期型标签可含前导零。符号标签如 `stable` 仍按原名查询。候选只进入待审补丁。Mac 受管滚动任务保留原有的渠道和写入审批。

#### 离线审核 Gradle

`project_plan` 根据已跟踪文件报告根目录 wrapper 属性的状态。`pinned` 表示官方分发 URL 和 SHA-256 字段符合要求。预览不下载 ZIP，无法验证文件内容、脚本或 JAR。

可选的 `gradle_reviews` 放在维护设置顶层。下例的 `demo` 是 `projects` 中对应仓库的目录名。把 `head` 换成生成报告时的完整 Git 提交 ID，并填写受信任的仓库外绝对路径。至少提供一份文件。

```toml
[gradle_reviews.demo]
head = "0123456789abcdef0123456789abcdef01234567"
report = "/absolute/path/to/dependencyUpdates/report.json"
nightly = "/absolute/path/to/gradle-nightly.json"
```

- `report` 使用 gradle-versions-plugin 0.67.0 生成的 JSON。只处理根构建和无独立 settings 的子项目，拒绝未解析、跳过、声明冲突或无法安全定位的依赖。
- `nightly` 使用来自 `https://services.gradle.org/versions/nightly` 的已审核元数据。仅修改受跟踪的 `gradle/wrapper/gradle-wrapper.properties`，保留原有脚本和 JAR。
- `project_review` 检查 Git 提交及输入是否变化。报告本身不证明生成时间或来源，须由提供者确认。Gradle 审核不运行 Gradle、wrapper 或构建脚本。其他已选审核仍可按各自规则运行工具。

## CLI 共享维护逻辑

下表按可执行入口列出本次核对的范围。基线是 `3ee3f64`。每行只统计表内写明的行为，不能用这个数字推算整款产品的功能覆盖率或设备验收结果。

| 行为 | 基线 | 共用 Rust 入口 | 平台边界 |
| --- | --- | --- | --- |
| 维护开始前排他，覆盖预命令到后置命令 | macOS CLI 和 Studio。Windows 仅部分操作加锁 | `main::run → maintenance::lock_cli_run → studio_core::locking::maintenance` | macOS 继续执行账户目录校验、恢复准入和 worker 描述符交接。Windows 原生自动化借用 CLI 锁，Neovim 再获取 Scoop 锁。Linux 根据根文件系统的设备号和 inode 划分作用域 |
| Git 通配符在探测仓库前排除缓存和嵌套临时目录 | 仅 macOS 滚动项目扫描已有此判断，三个 Git CLI 入口均未使用 | `RepoStep::glob_insert → visit_repositories → project_cache::CacheBoundary` | 明确指定的 Git 路径仍可使用。通配符不跟随目录链接和 Windows 重解析点。macOS 滚动依赖清单及 Windows 依赖审核还会检查跟踪文件的父目录 |
| uv 只在退避结束后重新确认工具未变时重试一次 | 三平台均在等待前检查，等待期间可能发生变化 | `uv::upgrade_tools → runner::retry_unchanged` | macOS 滚动 Cargo 复用同一判断。网络错误分类、工具版本读取与项目快照仍由对应工具提供 |
| 中断后阻止后续步骤、后置命令及结束时的交互操作 | 三平台的 Runner 已会停止步骤，但仍可能继续执行后置命令 | `ctrlc::check`、`ctrlc::backoff`、`Runner::execute`、`main::run` | Windows 控制台事件和 Unix 信号分别接收。检查点阻止下一次调度，不保证中止已运行的第三方进程 |
| 安装或验证失败后禁止自动重放整个软件包批次 | Windows WinGet、Scoop 和 macOS Cask 已接入 | `error::run_package_batch` | Windows 保留各软件源的完成检查。macOS 和 Linux 的 Homebrew Formula、Cask 使用同一批次边界。源刷新仍在边界之外 |
| Git 默认分支回退对照本次获取的提交核验落盘分支 | 三平台原先只比较前后是否有变化 | `RepoStep::pull_or_fetch_repo → verify_fetched_branch → revision::Revision` | 仅对内置单引用回退用本次 `FETCH_HEAD` 验证。自定义参数可能改变引用或禁止写入该文件。普通 pull、fetch 不额外访问远端来追逐新提交 |

以上六项在三平台都有调用方。macOS 继续使用原来的 Studio 状态目录及 `maintenance.lock`。Windows 沿用 `%LOCALAPPDATA%\Topgrade\maintenance.lock`，Linux 使用 `$XDG_STATE_HOME/topgrade/<设备号>-<inode>/maintenance.lock`，默认状态根目录为 `~/.local/state`。共享 HOME 的 Toolbx 只有在根文件系统身份不同时才与宿主分开，`TOPGRADE_PREFIX` 不参与锁判断。Windows、Linux 的预演无需获取写入锁。

`studio_core::revision::Revision` 同时用于 Cargo 部署、macOS Homebrew HEAD 的短提交比较、Windows Neovim nightly 的运行时提交核对及 Windows 项目索引的完整提交核对。Neovim 会保存本次发布页的目标版本、提交和下载摘要。项目索引必须匹配当前检出、原始提交和文件清单。Homebrew ABI 修复、MAS、Xcode、Windows 注册表、Scoop 清单及系统包管理器仍在各自适配器内。Linux 在 Studio 更新中心只读本机 Homebrew 清单，维护命令由 CLI 执行。

## 独立 AI 预览环境

三平台都可在 `[commands]` 中选用 `"AI preview" = "@studio:ai_preview"`。在上述维护设置中将 `ai` 指向可信、可恢复的虚拟环境绝对路径，可选 `ai_index` 指定不含凭据的 HTTPS 镜像，默认使用 PyPI。先设 `check_only = true` 核对已安装版本、依赖和 CPU 推理。检查会运行该环境的 Python 代码并写报告，无需查询索引。预演只显示任务名。

仅用于现有的独立环境，须排除系统包并能加载 ONNX、ONNX Runtime、OpenVINO、OpenCV Contrib 和 NumPy。使用支持 `uv pip compile` 和 `--no-sources` 的 uv。升级时允许预览版，限制 `numpy<2.5`，仅安装解析到的固定版本二进制包。可编辑包、直接 URL、重复或不完整的清单均会阻止写入。解析和安装时不要同时操作该环境。

变更前将原版本保存在环境根目录的 `previous.txt`。安装或探测失败时，只对仍符合原清单或本轮计划的环境尝试恢复，复核全部版本和推理结果。恢复仍需能取得原版本的二进制包。取消、额外改动、备份冲突或恢复核验失败时请先检查环境与清单。恢复成功也会报告本轮升级失败。

## Windows 更新完成状态

Scoop 使用现有 PowerShell 入口并显式传播子脚本退出码。更新后读取本地状态对象，仍有非 held 的过期包、失败安装、缺失依赖或已移除清单时报告未完成。状态按结构化字段判断。只有确认更新完成才执行可选清理。预演不会运行更新或额外状态查询。

WinGet 在升级后导出来源清单，并逐个核对默认参与搜索的来源，逐一检查所有适用来源，来源错误优先于剩余候选导致的部分完成。显式来源、用户的版本限制及未知版本包继续遵守 WinGet 原有范围；剩余候选报告未完成。该核验不等于覆盖未纳入 WinGet 的软件。

WSL 原生更新遇到不随界面语言变化的 HTTP 403／429 错误码时，可通过 WinGet 社区源的精确 `Microsoft.WSL` 稳定包更新或确认无适用更新。其他安装错误继续失败，预发布配置不会改走稳定渠道；备用升级结束后先核对精确包标识和已安装版本，再检查剩余候选。缺少安装记录时报告部分完成。GitHub 的匿名请求限额可能自行恢复，不把一次重试成功当作已永久消除限流。

GitHub CLI 技能更新先读取原生 JSON 跟踪状态；未 pin 且缺少来源的副本及原生警告会报告未完成，即使原命令最后输出已是最新并返回 0。没有符合条件的 GitHub 跟踪项时，直接返回盘点结果。其他安装器管理的副本保留原有文件和元数据。自定义更新器与 macOS 原生验证器保持各自的责任范围。

Windows 的 .NET daily SDK 和 dotnetup preview 由内置 Rust 步骤更新。旧配置中的标准启动命令会自动转入内置步骤。[Windows 配置与部署](../components/topgrade/profiles/windows/README.md)

同一 Windows 用户的普通 Scoop 更新、`windows_scoop_rolling` 和 `@studio:neovim_nightly` 共用事务锁。锁忙时等现有任务结束后再试。直接在 PowerShell 中运行 Scoop、使用旧版客户端或从其他账户操作仍需自行错开。

`topgrade --windows-profile-check-only --only windows_scoop_rolling` 只核对已用 Scoop 安装的 `nodejs-nightly` 和 `bun-canary`。分别对照安装清单与 `node.exe --version`、`bun.exe --revision`，按实际报告逐项确认。Neovim nightly 由下方独立任务核对官方 Windows 预构建包的摘要、安装清单与 `nvim.exe --version`。其他渠道仍由各自的安装器维护。

## Windows 原生维护任务

在 Topgrade 的 `[commands]` 下按需加入任务。未配置的任务不会自动启用。先用 `topgrade --only custom_commands --custom-commands "Project indexes" --dry-run` 检查选择。运行后查阅 `%LOCALAPPDATA%\Topgrade\reports` 中的任务报告。显式配置的 `report_dir` 仍适用于 `@studio:` 命令。Windows 原生任务接受 `--windows-profile-check-only`，此开关不约束普通自定义命令。

PowerToys 和 Python 预览版的状态文件分别为 `PowerToysPreview-latest.json` 和 `PythonPreview-latest.json`。PowerToys 的原始设置与安装日志、Python 旧版注册备份、需要保留的 Krita 恢复材料分别保存到 `%LOCALAPPDATA%\Topgrade\rollback` 下的独立目录。旧桌面记录不会被自动导入或删除。需要手工恢复时请保留原件。

```toml
[commands]
"Neovim Nightly" = "@studio:neovim_nightly"
"SQLite trunk and Python" = "@studio:sqlite_trunk"
"AI preview" = "@studio:ai_preview"
"npm bundled security" = "@studio:npm_bundled_security"
"Skills coverage" = "@studio:skills_coverage"
"CLI versions" = "@studio:cli_versions"
"Project indexes" = "@studio:project_indexes"
"Rolling project review" = "@studio:rolling_projects"
```

在 `%LOCALAPPDATA%\Topgrade\windows-maintenance.toml` 指定受信任的本机路径。只填写已启用任务的字段。以下路径为示例。

```toml
projects = ['C:\Projects\sample']
ai = 'C:\Tools\AI'
sqlite = 'C:\Tools\SQLite-Trunk'
vcvars = 'C:\Program Files\Microsoft Visual Studio\18\BuildTools\VC\Auxiliary\Build\vcvars64.bat'
```

- 项目索引在 `%LOCALAPPDATA%\Topgrade\project-indexes` 保存 HEAD、时间、已筛选的路径和 Git 对象标识，不复制源码。按目录名区分项目。
- 滚动审查只处理干净仓库中的根工作区 Cargo.lock 及 GitHub Actions 工作流。在临时目录解析兼容依赖，使用 Git 标签核对有完整版本注释的 SHA，拒绝移动的标签，用 pinact 离线检查。新补丁先经 `git apply --check` 再保存到 `%LOCALAPPDATA%\Topgrade\reviews\<仓库名>\<HEAD>\review.patch`。未提交的修改、待审补丁和核验失败会显示 PARTIAL。审查补丁后按项目流程合入，新 HEAD 将独立记录。自动维护不会向仓库应用补丁或推送。
- SQLite 使用官方 Git 仓库的 master 和 Visual Studio x64 工具链。每次检验 CLI、DLL 和独立 Python 进程的源码标识与数据库读写。新构建验证后替换专用目录中的 bin，保留 previous。系统 SQLite 不变。要核对终端实际使用的副本，在同一 PowerShell 中运行 `Get-Command sqlite3 -All` 和 `sqlite3 -init NUL :memory: "select sqlite_source_id()"`，将输出末尾的源码标识与专用目录 `bin/build.json` 的 `source` 比较。普通 Python 可能加载其他 SQLite 库。
- AI 任务只用于已有且可复原的独立 Python 虚拟环境。用 uv 选择二进制预览包，验证 OpenCV、ONNX 模型及两套 CPU 推理，失败时尝试按安装前版本恢复。可用 `ai_index` 指定 HTTPS 镜像。npm 任务向官方公告接口查询 npm 所带 undici、ip-address 的实际版本，发现公告时停止并提示更新。
- Neovim 任务适用于 Scoop 本地清单安装的 x64 Nightly。清单须位于 `%LOCALAPPDATA%\Topgrade\manifests\neovim-nightly.json`，下载地址为官方 nightly 的 nvim-win64.zip。依据 GitHub 发布的 SHA-256 生成新清单，保留 Scoop 校验并回读版本。同页版本冲突会阻止调用 Scoop。执行失败时只在清单仍与本轮写入完全相同时恢复原始字节，清单恢复不代表应用恢复。若无法安全写回，会尝试将原文另存为同目录下带原文摘要的 `.bak` 文件。没有选择该渠道时，Scoop 仍会优先处理同批其他软件。
- Skills 核对全局 skills 锁文件和 GitHub CLI 清单。只更新有锁文件的全局安装，不为未知文件推断来源。Claude Code 延用现有插件更新步骤。CLI 版本任务记录可用命令的实际输出。

## Windows ClamAV 病毒库更新

如果已经在 `%LOCALAPPDATA%\ClamAV\freshclam.conf` 配置了可用的 FreshClam，可以在现有的 `[windows]` 段加入 `clamav_user_config = true`。确保 `freshclam.exe` 在 PATH 中，并启用原生 `clam_av_db` 步骤。迁移时可移除同一病毒库的自定义更新入口，以免重复运行。先用 `topgrade --only clam_av_db --dry-run` 核对配置及调度范围，预演不会更新病毒库。

配置缺失、类型不符，或 ClamAV 子目录和配置文件使用 Windows 重解析点时会报告失败。原生步骤直接调用 FreshClam 更新病毒库，失败时不会尝试提权。病毒库和日志位置由本机 FreshClam 配置决定。 [ClamAV 更新文档](https://docs.clamav.net/manual/Usage/SignatureManagement.html#freshclam)

## macOS Topgrade

从旧 DevEnv Studio 迁入公开 fork 时，更新器只接受已核验的最后一份安装收据（提交 `83e12253`、组件树 `1fd1b474`），并要求目标包含交接提交 `7c911563`。后续更新继续核对实际安装提交的祖先关系。收据与二进制校验和不符时，更新会在替换前停止。

当前组件基于官方 [v18.0.0](https://github.com/topgrade-rs/topgrade/releases/tag/v18.0.0)，并同步了官方 main 至提交 `2ef9e08dfcad7d3fcd233581b7c79b3ef01310e3`。终端和 GUI 共用此组件。指定 `--only` 会覆盖配置中的 `misc.only`。旧参数 `--no-retry`、`--skip-notify`、`--no-self-update` 分别迁移到 `--no-ask-retry`、`--notify-end never`、`--disable self_update`。配置里的路径支持环境变量；字面量美元符号写作 `$$`。

`Project Source Indexes` 使用 Repomix 和 LeanCTX 为 `~/Downloads/GitHub` 下的 Git 项目更新私有索引。直接运行 `~/.local/bin/topgrade-project-indexes.py /path/to/checkout` 可单独刷新项目。索引只读取已提交的普通源码文件，先排除私有目录、再执行秘密扫描，最终仅保存相对路径和 token 计数。`${XDG_STATE_HOME:-$HOME/.local/state}/project-indexes/<checkout-name>/latest.json` 记录完整提交、工具版本、UTC 生成时间及检出目录的摘要。刷新时会将过时的已知索引移入 `history/`，将格式、路径或内容边界校验失败的普通私有索引移入 `quarantine/`。原文件保留以备核对。生成失败会报告错误，此时没有已核验的新索引，历史文件仍可查阅。

同目录的 `serena.json` 记录本地 Serena 版本及标准 `.serena/cache` 符号文件的大小、时间和状态。Serena 的符号缓存对应实时检出内容，由 Serena 按文件内容和语言服务器配置判断有效性。索引维护不会反序列化这些缓存，也不会启动语言服务器。结束对应项目的 Serena 会话后，可对明确指定的检出目录运行 `topgrade-project-indexes.py --quarantine-empty-serena-cache /path/to/checkout`，将空的符号缓存移入 `serena-quarantine/`。正常缓存、项目设置和记忆保留。已配置的项目可用 Serena 官方 `serena project index /path/to/checkout` 重建符号缓存，重建时还应核对工具是否报告部分文件失败。 [Serena 项目工作流](https://oraios.github.io/serena/02-usage/040_workflow.html)

「更新中心」从已核验的 Topgrade 引擎读取步骤目录。「更新任务」区分工具与缓存和只读诊断，默认零选中。可审核计数来自本机工具可用性。重跑前需重新检查。「终端维护」置顶 BetterDisplay 与 Homebrew HEAD-sync，并提供其余引擎步骤搜索和本机 profile 预演。预演读取本机 profile。命令行显式指定 `--only` 时，以该步骤列表覆盖 `misc.only`，并跳过全局前后置命令。配置迁移包仍是独立的备份和提取入口。

「Homebrew 已安装」读取本机 Formula 与 Cask，提供搜索、固定版本筛选和安装、链接、`opt` 详情，并展示读取命令。清单使用 Homebrew 的本地 JSON 列表，读取时关闭自动更新。单包安装、升级和卸载可由 Homebrew 官方应用处理。 [BrewUI](https://github.com/Homebrew/BrewUI)

「更新任务」的审核视图显示每项的命令或运行方式。任务结束后进入「执行记录」，可查看结果和本地输出，也可以独立刷新历史。

在 Apple Silicon 的「LLVM 工具链」中，用滚动 LLVM 跟进官方 LLVM main。Studio 核对完整提交，构建 `nyamiiko/tools/llvm-head`，并验证该工具链的 `opt` 和版本。需要命令行使用时，从 `brew --prefix llvm-head` 对应的 `bin` 选择工具。Xcode 仍使用自己的 SDK 和工具链。

Homebrew 的 `llvm` 仅用于兼容已安装配方。Homebrew Rust 可能在动态链接表中写入该配方的绝对路径和精确 LLVM ABI。应先迁移依赖，再让 Homebrew 自己验证并移除旧提供者。兼容依赖仍存在时，只接受已安装 ABI 系列的官方瓶装，验证 LLVM 和 Homebrew Rust 后才切换 pin。构建和审核中途发现配方、版本或链接变化时停止并保留原 keg。

首次构建 LLVM HEAD 时，Studio 使用私有 Git 缓存，核验完整提交后才发布缓存。后续构建复用缓存。自动更新期间官方 main 前进时，Studio 允许调整一次目标：重新查询官方 main，确认下载的提交正是该分支当前指向的提交，且包含计划中的提交，再用它核对 Homebrew 构建目录、写入事务记录并核验安装收据。手动审批始终绑定计划中的提交。复核失败会在安装前停止，并在摘要中说明原因。

普通 `topgrade -y` 默认跟进已安装的滚动 LLVM。有现存 Homebrew 兼容依赖时，HEAD-sync 在升级其余配方前核验并在同 ABI 系列内推进兼容瓶装。兼容 keg、`opt` 和 pin 均已清理且 Homebrew 报告依赖完整时，就只处理滚动 LLVM。配方预检如果要求隐式安装或升级 LLVM，会在写入前停止。更新中断时保留对应事务记录，供检查原 `opt` 和 pin。

不想每次等待耗时的滚动编译时，在现有 `topgrade.toml` 的 `[misc]` 中设置：

```toml
[misc]
skip_tool_updates = ["llvm_head"]
```

这是精确的受管工具更新排除列表，默认空。`llvm_head` 只跳过 macOS HEAD-sync 的新 LLVM HEAD 构建，不跳过稳定 ABI 兼容依赖、其他配方或未完成事务恢复；Windows 将来的受管 LLVM HEAD 适配器使用相同键（当前尚无定时构建适配器）。可选键还有 macOS 的 `gradle_nightly`，Windows 的 `dotnet_daily` 与 `dotnetup_preview`。明确的 .NET SDK check-only 仍可检查已安装版本。删除相应键即可恢复更新；这不是包管理器 pin，也不改变手动更新命令或第三方包管理器的行为。

LLVM 预览版的工作进程失败且事务恢复已确认时，本轮显示“部分完成”，已完成的 Homebrew 阶段不会被自动重试。恢复未完成时保留日志并报告失败。

macOS 批量升级前，Topgrade 先按已激活的版本区分 HEAD 和稳定版。第三方 tap 的稳定版通过 `brew fetch --formula --retry` 串行预取，失败时停止该批安装。不会自动重放部分完成的升级，也不会清空共享下载缓存。

内置 `mas` 步骤在客户端支持精确 JSON 查询时，与 `@studio:mas_verified` 共用检查和升级流程。先从目录筛选候选，再向 App Store 精确核对，仅升级确认过的 ID，最后复查。预演不访问商店。

精确查询本身可能启动下载。因此冻结期间，两条路径都在首次精确查询前排除 [Krita 的商店 ID 1594607976](https://apps.apple.com/app/id1594607976)，不按显示名过滤。若只剩被冻结的条目，直接结束。旧版受管配置中的 `$HOME/.local/bin/topgrade-mas-verified` 也走相同流程。直接调用新版独立脚本时，须传 `--enable-krita-updates` 才会在本次包含 Krita。若内置步骤遇到无法安全筛选的旧版 mas，默认暂缓该批次并报告部分完成。请升级 mas。只有显式解冻后才沿用旧客户端的全量升级。

精确查询停滞时，Topgrade 仅检查该查询进程组中 mas 的下载和交易服务中断记录。两项均出现 XPC 4097 时终止本次查询，安装前列出目录候选和可读的系统自动更新设置，报告部分完成并继续下一步。一次中断不足以判断签名被拒。诊断不可用时仍受查询时限保护。每轮都重新核对，无需维护系统构建号或工具版本清单。详见 [mas #1375](https://github.com/mas-cli/mas/issues/1375)。

系统的 [App Store 自动更新](https://support.apple.com/guide/app-store/mchlp2257/mac) 由 macOS 独立调度。Topgrade 不更改该设置，也不会据此将应用标记为已安装。两个服务同时断开后，Topgrade 用 `mas list --json` 只回读本轮候选 ID，最多等待 10 秒。安装前缺少精确核对时仍报告部分完成。安装命令成功后若精确复查遇到同样的断连，只有全部已确认目标的本地版本逐一匹配才算完成。缺失记录、重复 ID、回读失败或版本不符均不能证明安装成功，也不会触发重复安装。

Mac App Store 每次清单查询最多等待 90 秒。精确查询可能触发短暂下载或授权对话框，超时后回收该查询的进程组，报告未验证并禁止自动重跑整步。安装本身不受此查询时限影响。遇到超时请先检查 App Store 中的授权和下载状态。

Homebrew 的 `--fetch-HEAD` 用来判断是否过期，实际编译的提交由 Homebrew 暂存源码时决定。普通 Git HEAD 配方在活动目录、链接、来源和安装收据中的完整提交一致时记录 `VERIFIED_HEAD`。若复核时上游再次前移，`DEFERRED_HEAD` 会列出下轮候选，本轮不重复编译。未更新的旧安装、来源不符、链接损坏和需要精确配对的依赖仍单独报告。

技能目录按来源管理。GitHub 和 NPX 技能沿用客户端的发现路径及原有元数据，Cursor 的预置技能由 `~/.cursor/skills-cursor` 提供，经核验后同步到 `~/.agents/skills`。整份 Cursor 镜像缺失时从同名原生源恢复，源不可用或现有目录无法核验时保留现状并报告原因。手工改写的共享技能可以在 `~/.local/share/devenv-studio/reviewed-skills/<技能名>` 保存一份私有审核副本，目录权限设为 `0700`。审核时逐项比较两份目录的文件路径和内容，确认一致后显示“已审核的本地技能”，留在原路径供客户端使用。更新器不会改写这类技能或审核副本，修改后需重新核对审核副本。覆盖报告按 GitHub、NPX、Cursor 和审核本地副本列出归属。

检查后，「当前更新引擎」显示实际运行版本、组件树短标识及 profile 清单版本和摘要。展开来源可查看二进制路径、Studio 构建提交、完整组件树和两份 SHA-256。组件树区分同一个 Topgrade 版本下的不同源码，二进制摘要进一步区分产物。执行记录保留当时的引擎身份及可用回退候选。旧记录保留已写入的组件树，缺失字段保持未知。

Studio 使用绝对路径启动独立的 Topgrade。审核绑定二进制、受管配置和选中工具的身份。受限入口用 Rust 子进程执行白名单步骤，通过独立请求和事件记录汇报。运行记录和有界日志位于现有 Studio 数据目录的 `maintenance/runs`。普通终端入口、Studio 的相应 Mac 写操作和引擎切换共用维护锁。

当前 Rust 迁移的范围：

| 功能 | 正常 profile | GUI |
| --- | --- | --- |
| GitHub CLI Skills、Helm | 原生验证器保留归属、共享锁和缓存检查 | 可审核执行 |
| Homebrew 链接审计、CLI 版本报告 | Rust 审计与版本探测 | 可审核执行 |
| GitHub CLI 扩展、TLDR | Topgrade 自身步骤 | 可审核执行 |
| gcloud、MAS、Xcode Beta 选择 | Rust 保留重试、核验或回退边界 | 终端入口 |
| Homebrew HEAD-sync | Rust 跟进滚动 LLVM，保护现存的 Homebrew ABI 兼容依赖，并核验配对完整 SHA 和事务恢复 | 终端入口 |
| SQLite CLI、Python 3.15 SQLite | Rust 共享源码版本与更新锁，保留事务和运行时验证 | 终端入口 |
| Gradle Nightly | Rust 核对下载和安全解包，验证运行时后切换启动器 | 终端入口 |
| Krita Next、BetterDisplay、TourBox Beta、Xcode Beta 安装 | Rust 核对来源、包身份和安装回读；Krita 通过校验后清理本次暂存，其他应用沿用各自安装机制 | 终端入口 |
| 项目滚动依赖 | Rust 识别项目和依赖面，写入变更前备份与历史，执行受管工具并验证结果 | 终端入口 |
| NPX、设计包和 Cursor 覆盖检查 | Rust 管理归属、镜像、锁和可恢复激活，使用已固定版本的 NPX 更新工具 | 终端入口 |
| npm 捆绑依赖安全 | Rust 验证两份包目录、公告范围及交换事务 | 终端入口 |

旧的 Shell 和 Python 文件随 profile 保留，供兼容入口和回退使用。受管 Topgrade 流程使用 Rust 任务，按需调用 Homebrew、GitHub CLI、npm、Gradle 和厂商安装工具。Python 3.15 SQLite 的 ABI 验证继续通过目标解释器执行。

NPX 清理已确认退役的 `discovering-gcp-data-assets`。核对旧锁记录、本地内容、官方 `main` 中原目录已移除及后继 `discover-assets` 存在后，删除原技能、受管链接及对应锁条目。清理中断后可重试，其他来源与手动副本保留。macOS 受管配置将全局技能更新注册为常规 `Skills` 步骤，可用 `topgrade -y --only skills` 单独运行。来源更新延期时会列入汇总；安装或完整性核验出错时该步骤报失败，其他独立步骤仍会执行。 [官方添加记录](https://github.com/GoogleCloudPlatform/data-agent-kit-plugin/commit/5422f53e4333fe7f6f382be9689a1369dd8198fe) · [官方退役记录](https://github.com/GoogleCloudPlatform/data-agent-kit-plugin/commit/68924f89e78bc79c04c730eaba1dc8539529865f)

Windows 的 Krita 插件和画笔在写入前检查程序是否已经关闭。恢复日志位于 `krita-plugin-maintenance/pending-update`。若现有资源、备份或暂存位置在事务中被其他程序改动，先检查保留的日志和相关文件，再手动决定恢复方式。

Windows 的受管 Krita Next 要求 `ProductVersion` 中有一个 Git 构建编号。不同提交必须通过 KDE 合并基点核对，遇到较旧的版本、分叉、响应缺失或证据不完整时停止。只有确实要更新才下载目标包。对同名缓存也会与本次下载比较摘要，旧文件不匹配时保留现场。安装前复查程序、注册位置及已有偏好文件，安装后再检查发布者、版本和构建号。核对不会把较短的 Git 前缀当作更长的目标。

**Krita 自动更新默认冻结。** 现有配置无需迁移。默认跳过 macOS 的原生 Krita Next 绑定和受管旧启动器，以及 Windows 的程序、插件和笔刷更新。重命名命令、自动确认、重试和单独选择步骤均不会解冻。在已有的 `[misc]` 下添加 `krita_updates = true`，即可恢复原先选中的步骤。改回 `false` 或移除该项可重新冻结。Windows 仍支持显式 `--windows-profile-check-only`。单独调用旧版 Python 启动器的 `--topgrade` 模式还需传 `--enable-krita-updates`，手动核验、TourBox 和 BetterDisplay 保持独立。

Homebrew 发现已识别的 Krita Cask 时仅升级其他符合条件的项目，沿用原有 greedy 选择或由 brew cu 处理固定项。Scoop 将待更新的 Krita 从批次中排除，Chocolatey 合并已有排除项。WinGet 缺少单次排除参数，有 Krita 待更新时整个升级批次会报告部分完成。探测失败时不会继续该批次。这些限制只作用于 Topgrade 管理的更新路径，无法约束用户自行编写的任意脚本、外部自动更新、独立安装操作或操作系统依赖求解。

Krita Next 跟随 KDE 官方 `master/macos-universal` 滚动渠道。目录中最新发布的合格构建可以跨版本系列更新，Qt 5、Krita Plus 和稳定版使用独立渠道。同一应用版本的新 Git 提交仍会更新；同 Git SHA 的包若官方发布时间严格晚于收据中的安装时间，也作为重新打包候选核验，缺少或无效时间不推断为更新。候选与复制后的应用必须同时具有一致的 QtCore、QtGui 完整 `CFBundleVersion`，最低为 6.11.3。只有主、次版本号的元数据不能用于准入。没有较新构建证据且已装 Qt 不符合下限时，报告 `BLOCKED_INCOMPATIBLE_QT` 并返回失败；未来的新兼容候选仍可替换旧 Qt 构建。现有发布者、Git 祖先关系、禁止降级、锁、安装收据与交换恢复校验继续生效；成功安装的收据记录 `channel` 和 `qt_version`。原生更新器核对应用和收据后删除本次的旧应用。清理中断后，下次运行会按事务记录继续；遇到被替换的目录或应用则保留现场并报错。兼容 Python 入口使用同一渠道与 Qt 准入规则。

GitHub CLI 对 Gemini 中已核对的旧版 `discovering-gcp-data-assets` 单独迁移。先验证官方 `discover-assets` 候选，再切换并归档旧文件。有待更新的 GitHub 技能时，先用独立临时目录复现已安装版本，再核验并原子替换候选。替换后保留上一份目录。共享 NPX 锁逐字节保留。存在本地修改或无法复现旧版的技能报告延期。

项目滚动更新从 Git 跟踪的依赖清单识别更新范围。与受版本控制的 `pyproject.toml` 同目录的 `uv.lock` 也可随项目更新。被忽略的本地工具和参考项目不会自行进入更新计划。Cargo 自动更新尊重清单中的精确版本固定。带有未提交改动的仓库会在执行更新前延期，摘要按仓库列出待处理项。完成的自动更新记录原始提交、更新前后摘要和文件模式。后续运行只有在这些证据与当前草稿完全相符时才报告待审核的自动更新，并指向相应记录。BetterDisplay 使用官方 Sparkle 源和指定渠道进行更新检查，应用自身管理内部频道偏好。npm 检查使用本机已安装的 ncu，禁用依赖安装脚本。Gradle 依赖报告固定使用 0.67.0 插件；wrapper 仅更新校验通过的版本与分发属性，保留原启动脚本和 JAR。共享版本引用影响范围无法证明时，只记录发现的候选。旧独立滚动更新命令和预览应用手动启动选项仍可作为兼容入口。

取消在当前步骤结束后生效。超时或无法证明子进程结束时，保留中断记录，暂停新的维护操作。先检查任务和现存变更，再在终端运行已安装 Topgrade 的 `--studio-acknowledge-interruption`。如果中断记录缺少可核验的进程组信息，先人工确认没有残余进程并核验更新器状态，再保留该记录作恢复依据。

查询 Docker Hub 的官方 `library` 镜像标签与摘要时，使用临时空的凭据配置，避免调用系统凭据助手。其他镜像仍使用现有认证配置。查询超时或连接中断时，最多尝试三次。限流或重试耗尽会报告未完成。Cargo 只在明确的临时网络故障且 Git 基线、工作区和依赖快照仍未改变时重试一次。日志仅记录错误类别，避免写入私有仓库地址和认证信息。

Homebrew 公式步骤先刷新目录，再扫描并升级过期公式。所有 tap 干净时使用常规 `brew update`。存在本地改动时，公式步骤改用 Git 刷新 `homebrew/core` 和 tap 目录，并保留本地补丁。包含最新上游提交的 tap 直接报告当前，缺少的提交只在能快进且来件路径与本地改动不重叠时合入。分叉、路径重叠或缺少跟踪分支会延期，日志列出原因。这个分支的目录刷新使用 Git 中的公式，Homebrew 程序和 API 缓存由常规 `brew update` 刷新。仅指向自身的未跟踪 tap 显示为本地专用目录。官方 core 刷新失败时，公式升级停止。升级后再次核对本轮请求的公式。目录延期或仍有公式过期时，摘要显示“部分完成”并返回非零退出码。固定版本和独立管理的公式仍会列出排除原因。

tap 负责构建配方和自定义参数。已经按 HEAD 安装的 `nyamiiko/tools/libavif` 由公式中的官方 Git `main` 和 Topgrade 的 `--fetch-HEAD` 跟踪。只有上游改动触及构建要求、依赖版本、自定义参数或验证时，才需要更新这份公式。

项目发现和锁文件核对会先跳过 uv 的缓存目录和带有效 `CACHEDIR.TAG` 的缓存。相对的 `UV_CACHE_DIR` 按运行 uv 的项目目录解析。真实 Git 工作树和新增锁文件仍参与检查，读取失败会报告错误。

`topgrade --only uv` 分别核对各个工具的更新前后版本。启用自动重试时，只有遇到临时网络错误且版本未变的工具会重试一次。清单缺失、工具消失或环境损坏时不会把整批标为成功。取消普通任务时，即使当前子命令成功退出，也会停止后续任务。已配置的收尾命令沿用原有规则。

### 滚动更新的故障复盘与验收

`nyamiiko/headfixes/opencv` 继续跟踪 `5.x`。Git 下载策略从实际检出的源码确定 HEAD，防止 GitHub 分支在下载与编译之间前移而写错安装目录。激活时，带完整 Git 提交记录的 HEAD 必须与安装目录中的短提交一致。

若 Homebrew 已取消原 HEAD 的链接，恢复程序只在 `opt` 仍指向原目录、原配方和来源记录完整、提交一致且没有其他链接占位时调用 Homebrew 恢复，不覆盖已有文件。原升级错误仍会报告。需要单独执行恢复时，在临时配置的 `[commands]` 下添加 `"Recover Homebrew" = "@studio:brew_headsync_recover"`，运行 `topgrade --config <path> --only custom_commands --custom-commands "Recover Homebrew"`。该步骤使用常规事务锁，处理已有事务和链接记录，在刷新目录及启动新升级之前退出。

LLVM 和 ExifTool 曾在计划阶段与编译阶段看到不同的 HEAD。另一次升级改变了 llhttp 的动态库版本，下一步使用的 Homebrew Cargo 随即无法启动。Zsh 的并行安装失败后，旧 keg 仍在磁盘上，公共命令却已消失。这些故障横跨两条命令，单独测试某个构建或只看最后的退出码都容易漏掉。

| 阶段 | 更新器要验证的事实 |
| --- | --- |
| 计划 | 精确同步的工具使用已取得的源码提交。Homebrew 普通 HEAD 升级先刷新选中源码；拆批时先排查整批已知风险，每次写入前用该批实际参数和环境再预演。发现受保护的 LLVM 将被隐式改动时停止。 |
| 安装与恢复 | 普通公式升级在第一次写入前记录本批原来通过 Homebrew 链接的配方、版本及其实际提供的 `bin`、`sbin` 命令。无论 brew 成败，都回读这些配方的活动目录、链接记录、滚动渠道和仍随包提供的命令。两种错误同时发生时展示两者。 |
| 下次启动 | `brew-headsync/formula-links-pending.json` 仅存待核验的入口。进程中断后，先恢复已有事务及 LLVM pin，再核对这些入口。若只是公开命令链接消失，确认来源、渠道、活动 keg 和可执行文件均匹配后自动补回。核对成功就删除记录。遇到占位文件、链接冲突或归属不明时列出路径并保留现场。 |
| 汇总与重试 | 未完成的包和待审核项目报告部分完成。Scoop 与 WinGet 的源刷新仍可按配置重试；一旦调用批量安装，后续安装、状态读取或清理失败，外层均保留首轮错误。其他独立步骤可以继续。 |

新增滚动渠道时，用合成配方或模拟包管理器测试两种跨步骤变化：预演后依赖变化，和工具宣称已安装但用户入口丢失。再测试部分写入后出错、中断后再次启动，以及上游合法撤下旧命令。macOS 的 `Check` 工作流通过 `cargo test -p topgrade legacy_fixture_parity -- --ignored` 运行实际 Rust 更新流程，同时保留旧入口的用例。

摘要会显示模拟执行和后置命令的结果。显式配置或其引用无法读取或解析时，Topgrade 会在更新前停止。

## 本机构建与切换

Studio 桌面端与 Topgrade 引擎共用一个 Cargo 工作区、锁文件和 CI。GUI 继续通过现有命令和运行记录调用引擎，Topgrade 保持独立执行入口与原许可证。旧独立 fork 已归档，上游变更统一在这个仓库审核。

从旧结构首次升级时，先在本仓库构建新版 `devenv-studio`，再使用该版本运行 `topgrade-engine update`。旧版安装器只会导出旧的独立引擎目录，无法读取共用锁文件。

更新器读取 Studio checkout 已配置的跟踪分支。工作区干净且能快进时，更新器从跟踪的提交导出完整源码，在临时目录使用 Rust nightly 校验和构建。新增工作区模块和编译所需的数据文件会随提交一起导出。通过验证的候选文件与默认入口位于同一文件系统，最后一次重命名会将候选启用为 `~/.local/bin/topgrade` 普通文件。构建产物和验证目录只用于本次更新，引擎身份和摘要保存在当前文件的扩展属性中。

```sh
devenv-studio topgrade-engine plan /absolute/studio-checkout
devenv-studio topgrade-engine update /absolute/studio-checkout
devenv-studio topgrade-engine verify-current /absolute/studio-checkout
```

保留现有配置时，受管的普通文件安装可以用 `topgrade-engine update-cli`，再用 `topgrade-engine verify-cli` 核对程序。两个命令都需要上面的绝对仓库路径。前者保留已有配置回执的摘要，后者只核对二进制与跟踪提交。它们不读写个人配置。首次安装、旧符号链接迁移或需要同步受管文件时仍使用完整的 `update` 和 `verify-current`。

Studio 更新中心和 Topgrade 引擎共同使用 `studio-maintenance-protocol` 定义的维护请求、步骤标识和工具清单。引擎会核对请求中的运行编号与实际证据目录名称；平台适配器继续负责授权和执行。

已部署的 `~/.local/bin/topgrade-rustup-headsync update /absolute/studio-checkout` 调用同一个更新入口。它需要 `~/.local/bin/devenv-studio` 可执行。profile 仍按已记录的前镜像和原子文件替换流程部署。更新器识别现有的默认符号链接和普通文件，保留配置与现有事务记录。

### 跟进 Topgrade 官方版本

`topgrade-engine check-upstream /absolute/studio-checkout` 从该 checkout 当前提交读取 `topgrade-upstream.json`，通过 HTTPS 查询 Topgrade 官方 Git 标签，按版本号比较稳定版。输出记录 Studio 提交、已审核的标签对象和提交、当前最高稳定标签及检查时间。新版本显示 `new_release`。已审核标签被移动或消失时显示 `pin_changed` 或 `pin_missing`。普通版本检查只读 Git 引用，无需 GitHub 凭据。

发现官方新版本后，在隔离工作树导入并审核组件源码、共用 Cargo 锁文件及本机 profile，然后在同一 Studio 提交更新上游 pin。合入 Studio 跟踪分支后，常规滚动更新器会从新的项目 HEAD 构建。

不要直接用 Topgrade 官方独立构建替换 Studio 引擎。Studio 的 Windows profile 配置包含 `dotnet_daily`、`dotnetup_preview` 和 `profile_steps` 等扩展；独立构建不识别这些字段，会报错并继续以默认配置运行，导致配置的步骤未生效。升级官方源码时，应先将其合入 Studio 组件，再从同一 Studio 工作区构建和部署；切换前用 `topgrade --only dotnet_daily --dry-run` 验证本机配置可解析。

需要每日自动检查时，可自行启用只读 LaunchAgent。请从你信任且长期保留的 Topgrade GUI 二进制生成文件，将示例中的两条绝对路径换成本机实际位置：

```sh
agent="$HOME/Library/LaunchAgents/io.github.nowaytouse.topgrade.upstream.plist"
mkdir -p "$HOME/Library/LaunchAgents"
(umask 077; set -C; /absolute/Topgrade.app/Contents/MacOS/topgrade-gui topgrade-engine export-upstream-agent /absolute/studio-checkout > "$agent")
/usr/bin/plutil -lint "$agent"
/bin/launchctl bootstrap "gui/$(id -u)" "$agent"
```

新配置只安排 `record-upstream-snapshot`，使用导出时验证的 Studio 提交和公开上游标签、对象及提交 ID。后台无需访问 checkout（包括 Downloads、Documents），无需新增系统权限。导出是前台操作；更新上游 pin 后应重新导出并加载任务，使比较基准与当前 checkout 一致。JSON 的 `studio_commit` 明确记录比较基准，而不是后台重新读取的 HEAD。旧 `record-upstream <checkout>` 命令仍可前台使用。

首次加载和此后每日查询时，检查将最新成功结果原子写入原有 `~/Library/Application Support/DevEnv Studio Topgrade Upstream/status-v1.json`，不迁移或删除历史。用 `launchctl print "gui/$(id -u)/io.github.nowaytouse.topgrade.upstream"` 查看任务状态和退出码。断网或检查失败保留上次记录。迁移旧任务时，先生成并验证新 plist，备份旧 `org.devenv-studio.topgrade-upstream.plist`，bootout 原标签并将旧 plist 移出 LaunchAgents，再 bootstrap 新任务；不要同时加载两份。通过 `launchctl bootout "gui/$(id -u)/io.github.nowaytouse.topgrade.upstream"` 卸载；如需跨登录停用，将对应 plist 移出 LaunchAgents。

原有 Homebrew HEAD-sync 日志仍可由 Rust 入口恢复。组件在执行两项成对升级后先验证两份活动 keg 的完整 SHA，再枚举其余公式。收到 TERM 或 HUP 时，更新器持锁等待正在运行的子进程，随后恢复两份公式并以相应的退出状态结束。若第一项 keg 升级成功而第二项失败，请保留新旧 keg 和日志，核对两个 `opt` 指向与完整收据后再审阅配对恢复。若只有父进程被强制杀死，请先确认原来的 Homebrew 和构建子进程均已退出，再运行恢复。

HEAD-sync 在刷新目录前检查所有 tap。未解决的 Git 冲突会在构建前停止。存在本地改动、领先于上游的本地提交或缺少跟踪分支时，使用 Git 只抓取并按需快进各 tap。遇到分叉会保留本地提交并报告延期。工作区干净、没有本地提交且都有跟踪分支时才使用 `brew update`，完成后再次检查。启用受管 HEAD-sync 时，Apple Silicon 的 Cask 步骤关闭隐式目录刷新。两份活动 keg 已匹配目标完整 SHA 时，直接核验现有运行时，避免因后续公式失败而重建同一配对。普通批量升级保留 LLVM、LLVM HEAD 和版本化 LLVM 配方。

ggml 和 llama.cpp 仍同步到同一个完整 HEAD 提交。匹配后检查已安装依赖方的实际动态库路径，只重建仍引用旧 ABI 的包。重建前备份受影响的 keg，失败时恢复。对官方稳定版 Whisper 1.9.5 和 llama 1.x 的已知 CMake 兼容问题，暂时调整公式中的版本匹配，保留上游源码和原有命令集，随后恢复官方公式。没有待升级公式时也执行最终链接审计，坏链接会使步骤失败。

JPEG XL 待升级时，HEAD-sync 先单独处理这组配方。它从 Homebrew 已安装的依赖图出发，检查 keg 的实际动态库引用来识别需要重建的依赖方，保留原 tap、HEAD 或稳定渠道及构建选项。开始写入前保存可核验的旧 keg，并将重建所需的依赖升级目标一并记入事务日志。Homebrew 每次实际写入依赖前都要确认目标符合计划，并持久记录该次写入。构建或验收失败时恢复原安装，异常中断后的下一次 HEAD-sync 先恢复该事务。只有新链接和运行验证通过后才移出旧 JPEG XL keg，并在提交前检查事务所涉及的软件包。其余配方重新枚举并升级后，再检查全机链接，以捕获依赖图以外的损坏。即使 JPEG XL 本身已是当前版本，HEAD-sync 也会检查已安装依赖方。若瓶装配方仍引用旧 ABI，只重建受影响的依赖方，保留当前 JPEG XL；构建或核验失败时按清单恢复。

Mac App Store 已报告安装成功后，若精确核验暂时找不到本轮刚更新的应用 ID，最多等待 15 秒并复查。网络、授权、其他应用 ID 或无法验证的结果继续返回失败。

更新中心读取当前引擎身份和配置状态。终端可通过 `topgrade-engine verify-current /absolute/studio-checkout` 核对当前引擎及受管文件。若存在未完成的旧激活事务，先核对其记录与本机状态。历史日志和 profile 事务仍保留在原路径。

## 设备验收

macOS 先独立核对每个写入任务的目标、版本或缓存摘要，再运行已审核的单项，保存退出状态和读回结果。用相同范围复跑，记录成功变更、已是最新、跳过或失败。完整终端运行前另行核对有效 profile 的前置、后置和自定义命令，以及需要授权的任务。完整运行通过后重复同一范围，核对第二轮变化。

TLDR 刷新会按 tealdeer 选择的下载语言替换缓存。多语言用户应在 `tldr --show-paths` 显示的配置文件中显式指定 `[updates]` 下的 `download_languages`，例如 `["en", "zh"]`。受管 GUI 进程使用受限环境，单靠交互 shell 的语言变量可能让刷新丢失中文等缓存。验收时分别核对各语言页面。 [tealdeer 下载配置](https://docs.tealdeer.org/latest/config_updates.html)

macOS CLI 和 GUI 在 tealdeer 使用标准目录、官方源和显式语言列表时，先更新同卷临时缓存。官方发布包下载遇到 EOF、连接重置或超时，会改用一次 GitHub codeload 的 `tldr-pages/tldr` 主分支快照，保留许可证并只提取所选语言。快照可能比发布包更新。所有语言都有可读页面后才切换目录。自定义源、其他布局和未明确指定语言的配置交给原客户端更新。

Windows 在 LTSC 2021 和 LTSC 2024 分开记录系统版本、预览产物摘要、Studio 启动、WinGet 清单和实际权限提示。对同一来源中有唯一 ID 的非关键包，先记录已安装版本和明确目标版本，再执行 Studio 显示的单包终端命令，核对退出码和升级后的版本。两代设备各自通过后再开放 GUI 单包写入。

### Windows DNS 隔离验收

在 FlClash 的本地文件中保留 `dns.nameserver-policy`，导入后从生效配置核对该策略、HTTPS 上游、TUN 严格路由及 UDP／TCP 端口 53 接管。普通文件配置只接受部分全局覆盖字段，因此必须核对生效配置。记录 IPv6 与 LLMNR 的独立状态。维护记录中通过的组合使用原有的核心 IPv6 设置，LLMNR 已关闭，智能多宿主名称解析策略未配置。 [FlClash 配置合成源码](https://github.com/chen08209/FlClash/blob/v0.9.3/lib/providers/state/profile.dart) · [Mihomo TUN 配置](https://wiki.metacubex.one/en/config/inbound/tun/)

使用合成域名分别发出 UDP／TCP DNS 查询，再用 HTTPS 请求作正对照。只在短暂测试窗口对物理网卡统计端口 53 和 443 的出站事件及捕获丢失量。报告仅保存计数和测试范围，抓包内容留在本机并在测试结束后清理。分别记录 TUN 运行中、退出后和重启后的结果。发现连通性回退时恢复上一份已验收的客户端配置。

Studio 预览包包含 Studio 自己的可执行文件。引擎由本机单独构建。仓库内保留 Topgrade 源代码、第三方声明及 GPL 许可；分发引擎时须一并处理对应源码与构建材料。
