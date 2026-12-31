use super::*;
use brew_inventory::{Kind, Package};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Filter {
    #[default]
    All,
    Formula,
    Cask,
    Pinned,
}

impl Filter {
    fn includes(self, package: &Package) -> bool {
        match self {
            Self::All => true,
            Self::Formula => matches!(package.kind, Kind::Formula),
            Self::Cask => matches!(package.kind, Kind::Cask),
            Self::Pinned => package.pinned_version.is_some(),
        }
    }
}

#[derive(Default)]
pub(super) struct View {
    inventory: Option<brew_inventory::Inventory>,
    filter: Filter,
    list: presentation::InventoryList,
}

impl View {
    pub(super) fn accept(&mut self, inventory: BrewInventory) -> Notice {
        self.list.accept(
            &mut self.inventory,
            inventory,
            tx(
                "已读取 Homebrew 本机清单。",
                "Local Homebrew inventory loaded.",
            ),
        )
    }

    pub(super) fn has_inventory(&self) -> bool {
        self.inventory.is_some()
    }

    pub(super) fn show(&mut self, ui: &mut egui::Ui, busy: bool) -> bool {
        let refresh = presentation::inventory_intro(
            ui,
            "Homebrew",
            tx(
                "查看本机 Formula 和 Cask 的已安装版本、链接与固定状态。读取清单只查询本机。",
                "Browse installed formulae and casks, linked versions, and pins. The inventory reads local Homebrew data.",
            ),
            tx("读取已安装软件", "Read installed packages"),
            self.has_inventory(),
            busy,
        );
        let Some(inventory) = self.list.current(ui, &self.inventory) else {
            return refresh;
        };
        let formulae = inventory
            .packages
            .iter()
            .filter(|row| matches!(row.kind, Kind::Formula))
            .count();
        let casks = inventory.packages.len() - formulae;
        let pinned = inventory
            .packages
            .iter()
            .filter(|row| Filter::Pinned.includes(row))
            .count();
        let previous_filter = self.filter;
        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(
                &mut self.filter,
                Filter::All,
                lf!("全部 {}", "All {}", inventory.packages.len()),
            );
            ui.selectable_value(
                &mut self.filter,
                Filter::Formula,
                format!("Formula {formulae}"),
            );
            ui.selectable_value(&mut self.filter, Filter::Cask, format!("Cask {casks}"));
            ui.selectable_value(
                &mut self.filter,
                Filter::Pinned,
                lf!("已固定 {pinned}", "Pinned {pinned}"),
            );
        });
        self.list.search(
            ui,
            tx("搜索已安装软件", "Search installed packages"),
            self.filter != previous_filter,
        );
        if let Some(row) = self.list.show(
            ui,
            "update-homebrew-packages",
            &inventory.packages,
            tx(
                "没有已安装的 Formula 或 Cask。",
                "No installed formulae or casks.",
            ),
            |row, query| self.filter.includes(row) && row.name.to_ascii_lowercase().contains(query),
            |row| {
                let version = row
                    .opt_version
                    .as_deref()
                    .or(row.linked_version.as_deref())
                    .or(match row.versions.as_slice() {
                        [version] => Some(version.as_str()),
                        _ => None,
                    });
                let kind = kind_label(&row.kind);
                let summary = match version {
                    Some(version) => format!("{kind}  ·  {version}"),
                    None => kind.to_owned(),
                };
                (&row.name, summary)
            },
        ) {
            ui.add_space(8.0);
            surface_frame().show(ui, |ui| {
                ui.set_width(ui.available_width());
                show_package(ui, row);
            });
        }

        egui::CollapsingHeader::new(tx("本次读取命令", "Inventory command")).show(ui, |ui| {
            ui.label(RichText::new(inventory.command).monospace());
            if ui
                .add_enabled(
                    !self.list.stale() && !busy,
                    egui::Button::new(tx("复制命令", "Copy command")),
                )
                .clicked()
            {
                ui.ctx().copy_text(inventory.command.to_owned());
            }
        });
        refresh
    }
}

fn kind_label(kind: &Kind) -> &'static str {
    match kind {
        Kind::Formula => "Formula",
        Kind::Cask => "Cask",
    }
}

fn show_package(ui: &mut egui::Ui, row: &Package) {
    ui.strong(&row.name);
    ui.label(kind_label(&row.kind));
    ui.label(lf!(
        "已安装版本：{}",
        "Installed versions: {}",
        row.versions.join(" · ")
    ));
    for (label, version) in [
        (tx("已链接版本", "Linked version"), &row.linked_version),
        (
            tx("opt 指向的版本", "Version selected by opt"),
            &row.opt_version,
        ),
        (tx("固定版本", "Pinned version"), &row.pinned_version),
    ] {
        if let Some(version) = version {
            ui.label(format!("{label} · {version}"));
        }
    }
}
