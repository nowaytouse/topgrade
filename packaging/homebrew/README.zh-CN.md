# Nyamiiko Headfixes

[English](README.md) · 简体中文

## 安装配方

直接安装指定配方，将 `<formula>` 换成配方名称。

```sh
brew install nyamiiko/headfixes/<formula>
```

也可以先添加 tap，再按配方名称安装。

```sh
brew tap nyamiiko/headfixes
brew install <formula>
```

如使用 `brew bundle`，可将以下条目写入 `Brewfile`。

```ruby
tap "nyamiiko/headfixes"
brew "<formula>"
```

命令选项可查阅 `brew help`、`man brew` 或 [Homebrew 官方文档](https://docs.brew.sh)。

## 跟进上游

定时任务用 Homebrew 检查受跟踪配方是否有新的稳定版本，并为可更新项提交待审核的 PR。更新资格由 Homebrew 解析得到的 stable 配置决定，包含同时提供 stable 和 HEAD 的配方。纯 HEAD 配方会在摘要中说明，并跳过稳定版本 bump。Actions 摘要逐个列出配方结果。某项检查失败时，任务会保留失败状态。确认 tap 工作区没有变化后，检查可以继续到下一项。工作区发生变化时，任务停止并等待复核。

仅提供 HEAD 的配方通过 `brew upgrade --fetch-HEAD` 跟进上游分支。

可运行 `python3 scripts/test-autobump.py`，用合成仓库验证分派和失败路径。

## CI 与发布

[test-bot 工作流](.github/workflows/tests-desktop.yml) 在 macOS 26 上检查 tap 语法，并在 PR 上测试配方。各次检查的结果和生成的 bottle 见对应 Actions 记录。[上游更新工作流](.github/workflows/autobump.yml) 提交待审核的 PR。[bottle 发布工作流](.github/workflows/publish.yml) 按 PR 手动启动。
