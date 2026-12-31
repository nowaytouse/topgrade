# macOS、Windows 与 Linux 开发环境备份与配置

同一个 Rust 原生应用提供三平台本机清单采集与配置审核。macOS可用Homebrew Bundle配置所选formula/cask；Windows使用既有可信开发工具与软件适配器。Windows系统设置在Mac上继续保持预览。

## 实际流程

1. 明确点击采集本机开发环境，读取标准位置工具提供的已安装包清单和版本。启动应用和打开页面不会自动采集。
2. 检查各来源的状态、包名及版本（Mac 六类，Windows 当前格式六类，Linux 当前格式四类），搜索需要的条目。来源默认折叠并显示匹配数/总数，搜索自动展开有匹配的来源；展开列表按可视区域显示，不减少保存或迁移的条目。页面持续统计完整、部分、未找到和失败；不完整仍可保存，但不能当作完整环境。
3. 保存为新JSON备份。已有路径不会覆盖；取消或整体采集失败保留当前清单。载入其他备份时先完整校验，失败保留当前数据。
4. 按页面的平台提示继续：Mac清单在Mac优先进入环境配置，也可进入现有迁移工作台审核Windows映射。其他组合优先审核Windows映射，非Windows设备明确提示只能预览。报告按全部、已映射或其余说明过滤，每页20项；翻页和过滤保留勾选，合并包含整个报告内已勾选的可信请求。新分析初始没有勾选，软件、开发工具、电源和系统设置仍可一起保存和审核。

成功采集或载入另一份清单会清除旧搜索与相关Homebrew待审选择、确认和定位请求，保留独立工具配置、Windows工作区及最近执行历史。文件操作和映射入口在任务忙碌时拒绝修改当前请求；失败载入保留原清单、路径与待审状态。

这是环境清单备份，不是磁盘镜像或完整环境副本。不复制工具二进制、源码项目、配置文件、SSH/API密钥、数据库、虚拟环境或包缓存；不自动安装、更新、上传备份或执行还原命令。已安装版本是观测证据，不保证未来能重新取得相同版本与构建。

## macOS来源范围

- Homebrew公式和cask分别采集所有已安装版本；不刷新tap、不更新仓库、不运行bundle安装。
- Cargo采集标准用户安装根的已安装crate及版本。
- uv采集已安装tool环境，不导出项目依赖或虚拟环境内容。
- NPM采集标准Homebrew Node与npm位置的全局顶层包；不导出项目node_modules、用户npmrc或认证。完整已保存的Mac清单可在环境配置页选包重部署，支持原版本或dist-tag；不还原包脚本、二进制或传递依赖锁定。
- VS Code采集标准稳定版应用列出的扩展与版本；不导出编辑器设置、账号或登录状态。

工具来自支持的标准路径，不从导入文件执行程序或参数。未支持的安装位置会显示未找到，不能据此断言软件没有安装。每条命令有输出、时间和取消上限；进程输出错误、非零或不完整内容不会成为完整清单。原始报错可能包含用户路径或私有内容，因此备份使用固定脱敏诊断，包名与版本也经过格式校验；自定义tap等不支持身份会明确标示遗漏。

## Linux 来源范围

在备份页点击“采集本机开发环境”，或执行 `devenv-studio backup --output /absolute/path/environment-backup.json`。默认导出 Linux 第 2 版清单。第 1 版的 Cargo、uv 两类清单仍可载入。用 `~/.cargo/bin/cargo install --list --root ~/.cargo` 读取默认安装根。uv 依次检查 `~/.local/bin`、`/usr/local/bin` 和 `/usr/bin`，仅执行离线清单命令。不从 PATH 回退到任意同名程序。程序不可信时不会换一个路径冒充成功。

第 2 版增加用户级 npm 全局包和 VS Code 稳定版默认配置的扩展。npm 仅检查 `~/.local` 前缀。Node 与 npm 必须来自同一支持组合，依次查找 `~/.local`、`/usr/local`，最后检查 `/usr/bin/node` 和 `/usr/share/nodejs/npm` 或 `/usr/lib/node_modules/npm`。VS Code 仅检查 `~/.local/share/code` 和 `/usr/share/code`。Flatpak、Snap、Insiders 及远程配置不在范围内。

三个平台都直接运行选定的 Node 或 Electron 和随附的命令行脚本。npm 离线列出顶层包，禁用生命周期脚本，核对实际目录、包名和版本。找不到标准包路径、重复身份、链接包、来源异常和不完整的输出都会阻止该来源标记为完整。VS Code 使用 `--list-extensions --show-versions`，不接受大小写不同的重复标识。运行前后核对解释器和入口脚本，未验证这些程序的全部传递依赖。

三个平台均可载入 Linux 清单。`devenv-studio migrate --target win11-ltsc-2024 --input environment-backup.json` 只生成供审核的映射。只有完整来源中匹配 Windows 可信目录的项目会生成建议，版本只说明 Linux 当时的状态。不会依照导入版本安装或卸载软件。

## Windows来源范围

Windows采集Cargo、uv、NPM、Pip、VS Code与Scoop六类，复用现有可信路径发现和严格解析器；不运行安装、升级、来源刷新或工具链引导。Pip只覆盖一个选定的已注册标准64位CPython解释器可见的发行包，不包括其他解释器、Conda、虚拟环境或可编辑项目。Scoop保留受支持的官方bucket身份；不支持的状态会标为遗漏或部分，不能据此还原任意自定义bucket。当前不采集Windows软件全集或WinGet安装清单。异常、缺失和失败分别记录，不保存原始路径或命令日志。

## 原生配置与清单交换

环境配置页提供7个Mac基础候选（Git、rustup、uv、Node.js、Python3.14、CMake、VS Code）与有效Mac备份中完整Homebrew来源的条目。Mac选择独立于Windows工作区，默认全部关闭。勾选后可审核、导出标准Brewfile，已有文件不覆盖。Git 全局配置另有跨 macOS、Windows 和 Linux 的九项白名单档案；它是独立的用户选择性配置迁移，不属于 Mac 软件清单，也不包含凭据、代理或其他 Git 配置。

用途准备复用上述候选：Rust基础包含Git、rustup、CMake、VS Code；Python基础包含Git、uv、Python3.14、VS Code；Web基础包含Git、Node.js、VS Code。每个集合完整校验后再与已有选择合并，使用补齐模式，清除旧确认和结果并定位审核区；重复点击不会删除原有选择。忙碌时不改请求，也不改Rust渠道、其他提供程序或Windows工作区。用途只准备基础依赖；运行时、项目依赖、NPM包和编辑器扩展仍需各自审核，不代表完整语言环境已就绪。

Topgrade、Git、Rust、uv、Cargo空面板初始收起，已有清单、草稿或结果会影响标题提示和首次展开；用户主动收起后不会被下一帧重新展开，选择与确认仍保留。Rust/uv/mise成功读取清单即使不弹提示，也会更新状态页最近结果；取消和错误仍可见。Rust面板的mise导出只生成Rust清单，其他core运行时的锁定和安装在独立mise面板操作。

在Mac执行需要已保存且内容未变的Mac清单、用户明确确认、可用Homebrew及本地运行时。载入的备份可以来自另一台Mac，不代表本机当前状态，也不是恢复点。执行重新生成私有临时Brewfile，仅含有效brew/cask身份；不执行外部编辑的Brewfile或任意Ruby内容。先bundle install --no-upgrade，再独立bundle check --no-upgrade；不运行cleanup、uninstall、force或zap。依赖可能改变或升级，取消和失败可能留下已执行部分，没有自动回滚；结果仅验证已安装存在，不验证历史版本、CLI或项目构建。执行前先在本地应用数据的environment-history私有运行目录重新采集并保存本机before.json（Homebrew两类必须完整），再保存并同步精确request.json；任一步失败都不运行变更命令；执行后另存脱敏result.json。只有started而没有结果的记录代表完成状态未知，不能当作成功或恢复点；结果持久化失败也不会报告成功。最近结果另可导出JSON，取消后后代安装器可能继续运行。Cargo、uv 与 VS Code 扩展已有独立 Mac 重部署流程。VS Code 扩展部署只操作稳定版默认用户配置文件，不恢复账号或同步状态；编辑器设置由独立的 21 项白名单档案逐项迁移，保留 JSONC 注释及未选设置。扩展身份与版本经 CLI 回读，但 Marketplace 后续版本、扩展行为和其他用户数据不受此清单保证。Cargo HEAD 仅来自固定审核仓库，并保存解析到的提交号；安装后 Cargo 清单只能回读包名和版本。

Windows继续使用原有可信方案流程，Windows备份按同提供程序精确身份匹配，未知项手动审核。WinGet清单导出只含当前Windows方案选中的软件与固定官方SourceDetails，不包含其他提供程序、版本锁、自定义来源或安装参数；完整跨工具档案仍使用应用档案。Windows执行保留现有LTSC版本门禁，不推断其他Windows版本兼容。

成熟GitHub项目的固定版本、许可证、实际接入与设计参考见ENVIRONMENT_SOURCES.md。

## 文件与迁移

原生备份按platform和schema固定来源集合：Mac仍为schema 1六来源；Windows当前为schema 2六来源（含Scoop），继续接受旧schema 1五来源；记录采集时间、状态、包名、版本及范围警告。读取有1MiB、条目数、字符串、重复键/身份和版本限制，拒绝未知格式和符号链接文件。存储使用同目录临时文件及不覆盖式发布，不会覆盖既有备份。

Windows映射复用当前可信目录和固定来源，包含Homebrew产品映射、Cargo/uv/NPM身份和VS Code扩展。只有状态完整的来源参与；不完整或未知来源保持说明。版本不会拼入安装命令，不把Mac二进制或Homebrew依赖图当作Windows对等。OpenCV等映射保留Python绑定与完整SDK的差异。导入不改变Mac环境。

WinGet导出文件是独立的迁移输入，不属于上述工具备份schema；请在“迁移与映射”载入，或从环境配置页的Windows清单区域进入。识别标准社区来源声明和可信目录身份后，报告仍初始未选；未知源/软件、重复身份及额外安装要求可见但不自动转换为任务。原版本和自定义安装行为不恢复，WinGet导出本身也可能遗漏无法识别的软件，不能当成Windows软件全集备份。

examples/mac-development-backup.json是合成示例，不是用户机器清单。真实备份应存仓库之外，并自行选择分享范围；应用没有上传入口。
