use super::*;
use maintenance::windows_updates::{self, TerminalCommands};
use windows_inventory::{Inventory, Package};

#[derive(Default)]
pub(super) struct View {
    inventory: Option<Inventory>,
    list: presentation::InventoryList,
}

impl View {
    pub(super) fn accept(&mut self, result: WindowsInventory) -> Notice {
        self.list.accept(
            &mut self.inventory,
            result,
            tx(
                "已读取 WinGet 可识别的软件。",
                "Loaded the packages recognized by WinGet.",
            ),
        )
    }

    fn commands(&self, package: &Package) -> Option<TerminalCommands> {
        if self.list.stale() {
            return None;
        }
        windows_updates::commands(package)
    }

    pub(super) fn has_inventory(&self) -> bool {
        self.inventory.is_some()
    }

    pub(super) fn show(&mut self, ui: &mut egui::Ui, busy: bool) -> bool {
        let refresh = presentation::inventory_intro(
            ui,
            "WinGet",
            tx(
                "查看 WinGet 能识别的软件、来源和已安装版本。部分软件缺少版本信息，可用更新需单独检查。",
                "Browse packages and sources recognized by WinGet. Some installed versions may be missing. Available updates are checked separately.",
            ),
            tx("读取 WinGet 清单", "Read WinGet inventory"),
            self.has_inventory(),
            busy,
        );
        let Some(inventory) = self.list.current(ui, &self.inventory) else {
            return refresh;
        };
        ui.add_space(8.0);
        ui.label(lf!(
            "WinGet 导出 {} 项",
            "WinGet exported {} packages",
            inventory.packages.len()
        ));
        self.list.search(
            ui,
            tx(
                "搜索包 ID、来源或版本",
                "Search package ID, source, or version",
            ),
            false,
        );
        if let Some(package) = self.list.show(
            ui,
            "update-winget-packages",
            &inventory.packages,
            tx(
                "WinGet 未导出匹配的软件。",
                "WinGet exported no matched packages.",
            ),
            |package, query| {
                [
                    &*package.id,
                    &*package.source,
                    package.version.as_deref().unwrap_or_default(),
                ]
                .iter()
                .any(|value| value.to_ascii_lowercase().contains(query))
            },
            |package| {
                let version = package
                    .version
                    .as_deref()
                    .unwrap_or_else(|| tx("版本未知", "Version unknown"));
                (&package.id, format!("{} · {version}", package.source))
            },
        ) {
            ui.add_space(8.0);
            surface_frame().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.strong(&package.id);
                ui.label(lf!("来源 · {}", "Source · {}", package.source));
                ui.label(lf!(
                    "导出版本 · {}",
                    "Exported version · {}",
                    package.version.as_deref().unwrap_or_else(|| tx("未知", "Unknown"))
                ));
                if let Some(commands) = self.commands(package) {
                    ui.add_space(8.0);
                    ui.strong(tx("在终端核对和升级此软件", "Check and upgrade this package in Terminal"));
                    ui.label(tx(
                        "先运行核对命令，再决定是否升级。Studio 只复制命令，终端中的操作由你确认。",
                        "Run the check first, then decide whether to upgrade. Studio copies the commands for you to review and run in Terminal.",
                    ));
                    command_row(ui, &commands.check, tx("复制核对命令", "Copy check command"), busy);
                    command_row(ui, &commands.upgrade, tx("复制单包升级命令", "Copy package upgrade command"), busy);
                } else if !self.list.stale() {
                    ui.label(tx(
                        "只有来源和身份明确的官方 WinGet 社区包可生成单包命令。",
                        "Per-package commands are available for unambiguous packages from the official WinGet community source.",
                    ));
                }
            });
        }
        egui::CollapsingHeader::new(tx("读取命令示例", "Inventory command example")).show(
            ui,
            |ui| {
                ui.label(RichText::new(inventory.command).monospace());
            },
        );
        refresh
    }
}

fn command_row(ui: &mut egui::Ui, command: &str, label: &str, busy: bool) {
    ui.label(RichText::new(command).monospace());
    if ui.add_enabled(!busy, egui::Button::new(label)).clicked() {
        ui.ctx().copy_text(command.to_owned());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_refresh_retains_inventory_but_blocks_old_commands() {
        let package = Package {
            id: "Git.Git".into(),
            source: "winget".into(),
            version: Some("2.50.0".into()),
            official_winget: true,
            can_target: true,
        };
        let inventory = Inventory {
            packages: vec![package],
            command: "winget export",
        };
        let mut view = View::default();
        assert!(!view.accept(Ok(inventory)).error);
        assert!(
            view.commands(&view.inventory.as_ref().unwrap().packages[0])
                .is_some()
        );
        assert!(view.accept(Err("failed refresh".into())).error);
        assert!(
            view.commands(&view.inventory.as_ref().unwrap().packages[0])
                .is_none()
        );
    }
}
