use super::*;
use egui::{FontId, Rect};

pub(super) fn tab(
    ui: &mut egui::Ui,
    current: &mut Section,
    section: Section,
    icon: Icon,
    label: &str,
) {
    let colors = palette();
    let selected = *current == section;
    let ink = if selected {
        colors.accent
    } else {
        colors.muted
    };
    let response = ui.add(
        egui::Button::selectable(
            selected,
            (icon.atom(16.0, ink), RichText::new(label).color(ink)),
        )
        .frame(false)
        .min_size(egui::vec2(0.0, 38.0)),
    );
    if selected || response.has_focus() {
        ui.painter().hline(
            response.rect.x_range(),
            response.rect.bottom(),
            Stroke::new(2.0, ink),
        );
    }
    if response.clicked() {
        *current = section;
    }
}

fn inventory_artwork(ui: &egui::Ui, rect: Rect) {
    let id = egui::Id::unique("inventory-artwork");
    let texture = ui
        .ctx()
        .data(|data| data.get_temp::<egui::TextureHandle>(id));
    let texture = texture.unwrap_or_else(|| {
        let rgba = image::load_from_memory_with_format(
            include_bytes!("../../../assets/inventory.png"),
            image::ImageFormat::Png,
        )
        .expect("embedded inventory illustration")
        .into_rgba8();
        let image = egui::ColorImage::from_rgba_unmultiplied(
            [rgba.width() as usize, rgba.height() as usize],
            &rgba,
        );
        let texture =
            ui.ctx()
                .load_texture("inventory-artwork", image, egui::TextureOptions::LINEAR);
        ui.ctx()
            .data_mut(|data| data.insert_temp(id, texture.clone()));
        texture
    });
    let size = texture.size_vec2();
    let scale = (rect.width() / size.x).min(rect.height() / size.y);
    ui.painter().image(
        texture.id(),
        Rect::from_center_size(rect.center(), size * scale),
        Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
        Color32::WHITE,
    );
}

pub(super) fn inventory_intro(
    ui: &mut egui::Ui,
    provider: &str,
    description: &str,
    read: &str,
    loaded: bool,
    busy: bool,
) -> bool {
    let colors = palette();
    let title = tx("已安装的软件", "Installed software");
    if loaded {
        ui.horizontal_wrapped(|ui| {
            ui.heading(title);
            ui.label(RichText::new(provider).color(colors.muted));
        });
        ui.label(RichText::new(description).color(colors.muted));
        return primary(ui, tx("刷新清单", "Refresh inventory"), !busy).clicked();
    }
    let wide = ui.available_width() >= 620.0;
    let padding = if wide { 26 } else { 18 };
    egui::Frame::new()
        .fill(colors.surface.lerp_to_gamma(colors.wash, 0.80))
        .stroke(Stroke::new(1.0, colors.line))
        .corner_radius(16)
        .inner_margin(egui::Margin::symmetric(padding, padding))
        .show(ui, |ui| {
            let width = ui.available_width();
            let art_width = if wide { (width * 0.35).min(260.0) } else { 0.0 };
            let text_width = if wide {
                width - art_width - ui.spacing().item_spacing.x
            } else {
                width
            };
            ui.horizontal(|ui| {
                let clicked = ui
                    .allocate_ui_with_layout(
                        egui::vec2(text_width, 0.0),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            ui.set_width(text_width);
                            ui.horizontal(|ui| {
                                Icon::Terminal.show(ui, 15.0, colors.accent);
                                ui.label(
                                    RichText::new(provider)
                                        .monospace()
                                        .size(13.0)
                                        .strong()
                                        .color(colors.accent),
                                );
                            });
                            ui.add_space(3.0);
                            ui.label(
                                RichText::new(title)
                                    .size(if wide { 30.0 } else { 24.0 })
                                    .strong()
                                    .color(colors.ink),
                            );
                            ui.label(RichText::new(description).size(14.0).color(colors.muted));
                            ui.add_space(9.0);
                            primary(ui, read, !busy).clicked()
                        },
                    )
                    .inner;
                if wide {
                    let (rect, _) =
                        ui.allocate_exact_size(egui::vec2(art_width, 175.0), egui::Sense::hover());
                    let dot = colors.wash.lerp_to_gamma(colors.muted, 0.24);
                    let pitch = 16.0;
                    for col in 0..(rect.width() / pitch) as i32 {
                        for row in 0..(rect.height() / pitch) as i32 {
                            ui.painter().circle_filled(
                                rect.min
                                    + egui::vec2(
                                        (col as f32 + 0.5) * pitch,
                                        (row as f32 + 0.5) * pitch,
                                    ),
                                0.85,
                                dot,
                            );
                        }
                    }
                    inventory_artwork(ui, rect);
                }
                clicked
            })
            .inner
        })
        .inner
}

fn inventory_search(ui: &mut egui::Ui, query: &mut String, hint: &str) -> bool {
    let colors = palette();
    let mut field = egui::Frame::new()
        .fill(colors.surface)
        .corner_radius(7)
        .stroke(Stroke::new(1.0, colors.line))
        .inner_margin(egui::Margin::symmetric(10, 4))
        .begin(ui);
    let response = field
        .content_ui
        .horizontal(|ui| {
            Icon::Search.show(ui, 15.0, colors.muted);
            ui.add(
                egui::TextEdit::singleline(query)
                    .hint_text(hint)
                    .frame(egui::Frame::NONE)
                    .desired_width(ui.available_width()),
            )
            .on_hover_text(hint)
        })
        .inner;
    if response.has_focus() {
        field.frame.stroke = Stroke::new(1.5, colors.accent);
    }
    field.end(ui);
    response.changed()
}

/// Selection belongs to one inventory and one filter. Row numbers always
/// refer to the underlying package list, even in a filtered, scrolled view.
#[derive(Default)]
pub(super) struct InventoryList {
    query: String,
    selected: Option<usize>,
    scroll_to_top: bool,
    error: Option<String>,
}

impl InventoryList {
    pub(super) fn accept<T>(
        &mut self,
        current: &mut Option<T>,
        result: Result<T, String>,
        loaded: &str,
    ) -> Notice {
        self.reset();
        match result {
            Ok(value) => {
                *current = Some(value);
                self.error = None;
                Notice {
                    text: loaded.into(),
                    error: false,
                }
            }
            Err(message) => {
                self.error = Some(message.clone());
                Notice {
                    text: message,
                    error: true,
                }
            }
        }
    }

    pub(super) fn stale(&self) -> bool {
        self.error.is_some()
    }

    pub(super) fn current<'a, T>(
        &self,
        ui: &mut egui::Ui,
        inventory: &'a Option<T>,
    ) -> Option<&'a T> {
        if let Some(error) = &self.error {
            ui.colored_label(palette().danger, error);
            if inventory.is_some() {
                ui.label(tx("显示上一次成功读取的清单。刷新成功后可重新使用命令。","Showing the last successful inventory. Refresh successfully to use commands again."));
            }
        }
        inventory.as_ref()
    }

    pub(super) fn reset(&mut self) {
        self.selected = None;
        self.scroll_to_top = true;
    }

    pub(super) fn search(&mut self, ui: &mut egui::Ui, hint: &str, filter_changed: bool) {
        if inventory_search(ui, &mut self.query, hint) || filter_changed {
            self.reset();
        }
    }

    fn visible<'a, T>(
        &mut self,
        packages: &'a [T],
        includes: impl Fn(&T, &str) -> bool,
    ) -> Vec<(usize, &'a T)> {
        let query = self.query.trim().to_ascii_lowercase();
        let rows = packages
            .iter()
            .enumerate()
            .filter(|(_, row)| includes(row, &query))
            .collect::<Vec<_>>();
        if let Some(index) = self.selected
            && !rows.iter().any(|(i, _)| *i == index)
        {
            self.reset();
        }
        rows
    }

    pub(super) fn show<'a, T>(
        &mut self,
        ui: &mut egui::Ui,
        id: &str,
        packages: &'a [T],
        empty: &str,
        includes: impl Fn(&T, &str) -> bool,
        row_text: impl Fn(&T) -> (&str, String),
    ) -> Option<&'a T> {
        let visible = self.visible(packages, includes);
        if visible.is_empty() {
            ui.label(if packages.is_empty() {
                empty
            } else {
                tx("没有符合条件的软件。", "No matching packages.")
            });
            return None;
        }
        let height = ui.spacing().interact_size.y.max(28.0);
        let mut list = egui::ScrollArea::vertical().id_salt(id).max_height(280.0);
        if std::mem::take(&mut self.scroll_to_top) {
            list = list.vertical_scroll_offset(0.0);
        }
        let colors = palette();
        list.show_rows(ui, height, visible.len(), |ui, range| {
            for &(index, row) in &visible[range] {
                let (title, summary) = row_text(row);
                let selected = self.selected == Some(index);
                let mut button =
                    egui::Button::selectable(selected, RichText::new(title).color(colors.ink))
                        .right_text(RichText::new(summary).color(colors.muted))
                        .truncate();
                if selected {
                    button = button.fill(colors.wash);
                }
                if ui
                    .add_sized([ui.available_width(), height], button)
                    .clicked()
                {
                    self.selected = Some(index);
                }
            }
        });
        self.selected.and_then(|index| packages.get(index))
    }
}

#[test]
fn installed_rows_keep_source_indices_and_never_keep_hidden_or_replaced_selections() {
    let mut list = InventoryList {
        query: "   BETA ".into(),
        selected: Some(2),
        ..Default::default()
    };
    let names = ["alpha", "beta", "beta2"];
    let search = |row: &&str, query: &str| row.contains(query);
    assert_eq!(list.visible(&names, search), [(1, &"beta"), (2, &"beta2")]);
    assert_eq!(list.selected, Some(2));
    assert!(!list.scroll_to_top);
    list.query = "alpha".into();
    assert_eq!(list.visible(&names, search), [(0, &"alpha")]);
    assert!(list.selected.is_none() && list.scroll_to_top);
    let mut data = None;
    assert!(!list.accept(&mut data, Ok(1), "loaded").error);
    list.selected = Some(0);
    assert!(list.accept(&mut data, Err("failed".into()), "loaded").error);
    assert!(list.selected.is_none() && list.stale());
    assert_eq!(data, Some(1));
    assert!(!list.accept(&mut data, Ok(2), "loaded").error);
    assert!(!list.stale());
    assert_eq!(data, Some(2));
    list.selected = Some(0);
    list.reset();
    assert_eq!(list.query, "alpha");
    assert!(list.selected.is_none() && list.scroll_to_top);
    let ctx = egui::Context::default();
    let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
        egui::CentralPanel::default().show(ui, |ui| {
            list.selected = Some(0);
            let selected = list.show(ui, "test-inventory", &names, "empty", search, |name| {
                (*name, "1.0".into())
            });
            assert_eq!(selected, Some(&"alpha"));
            assert!(!list.scroll_to_top);
            list.search(ui, "test", true);
            assert!(list.selected.is_none() && list.scroll_to_top);
        });
    });
    output.textures_delta.clear();
}

fn destination_card(ui: &mut egui::Ui, page: Page, description: &str, row: bool) -> egui::Response {
    let colors = palette();
    let width = ui.available_width();
    let text_width = (width - if row { 98.0 } else { 32.0 }).max(1.0);
    let painter = ui.painter();
    let title = painter.layout(
        page.title().into(),
        FontId::proportional(17.0),
        colors.ink,
        text_width,
    );
    let body = painter.layout(
        description.into(),
        FontId::proportional(13.0),
        colors.muted,
        text_width,
    );
    let height = if row {
        30.0 + title.size().y + 5.0 + body.size().y
    } else {
        72.0 + title.size().y + 5.0 + body.size().y.max(32.0)
    };
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), page.title())
    });
    let painter = ui.painter();
    let highlighted = response.has_focus() || response.hovered();
    painter.rect_filled(rect, 12, colors.surface);
    painter.rect_stroke(
        rect,
        12,
        Stroke::new(
            if highlighted { 1.5 } else { 1.0 },
            if highlighted {
                colors.accent
            } else {
                colors.line
            },
        ),
        egui::StrokeKind::Inside,
    );
    let top = rect.min + egui::vec2(16.0, 15.0);
    let chip = Rect::from_min_size(top, Vec2::splat(32.0));
    painter.rect_filled(chip, 8, colors.wash);
    page.icon().paint(painter, chip.shrink(7.0), colors.accent);
    Icon::Right.paint(
        painter,
        Rect::from_center_size(
            egui::pos2(rect.right() - 21.0, chip.center().y),
            Vec2::splat(14.0),
        ),
        if highlighted {
            colors.accent
        } else {
            colors.muted
        },
    );
    let heading = top
        + if row {
            egui::vec2(44.0, 0.0)
        } else {
            egui::vec2(0.0, 42.0)
        };
    let detail = heading + egui::vec2(0.0, title.size().y + 5.0);
    painter.galley(heading, title, colors.ink);
    painter.galley(detail, body, colors.muted);
    response
        .on_hover_text(description)
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub(super) fn shortcuts(ui: &mut egui::Ui, destinations: [(Page, &str); 3]) -> Option<Page> {
    ui.add_space(16.0);
    ui.label(
        RichText::new(tx("常用工具", "Quick access"))
            .size(20.0)
            .strong()
            .color(palette().ink),
    );
    ui.add_space(3.0);
    let row = ui.available_width() < 660.0;
    let mut target = None;
    let mut card = |ui: &mut egui::Ui, (page, detail)| {
        if destination_card(ui, page, detail, row).clicked() {
            target = Some(page);
        }
    };
    if !row {
        ui.columns(destinations.len(), |columns| {
            for (column, destination) in columns.iter_mut().zip(destinations) {
                card(column, destination);
            }
        });
    } else {
        for destination in destinations {
            card(ui, destination);
        }
    }
    target
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcut_buttons_reflow_and_open_the_same_destination() {
        for width in [490.0, 900.0] {
            let ctx = egui::Context::default();
            ctx.enable_accesskit();
            let destinations = [
                (Page::Software, "Packages"),
                (Page::Workbench, "Settings"),
                (Page::Maintenance, "Repairs"),
            ];
            let render = |events| {
                let mut selected = None;
                let mut output = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(width, 600.0),
                        )),
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        egui::CentralPanel::default().show(ui, |ui| {
                            selected = shortcuts(ui, destinations);
                        });
                    },
                );
                output.textures_delta.clear();
                (selected, output)
            };
            let (selected, frame) = render(vec![]);
            assert!(selected.is_none());
            let nodes = frame.platform_output.accesskit_update.unwrap().nodes;
            let bounds = destinations.map(|(page, description)| {
                let node = nodes
                    .iter()
                    .map(|(_, node)| node)
                    .find(|node| {
                        node.role() == egui::Role::Button && node.label() == Some(page.title())
                    })
                    .unwrap();
                assert_eq!(node.description(), Some(description));
                let bounds = node.bounds().unwrap();
                assert!(bounds.x0 >= 0.0 && bounds.x1 <= f64::from(width));
                bounds
            });
            if width < 660.0 {
                assert!(bounds[0].y1 <= bounds[1].y0 && bounds[1].y1 <= bounds[2].y0);
            } else {
                assert!(bounds[0].x1 <= bounds[1].x0 && bounds[1].x1 <= bounds[2].x0);
            }
            let key = |key, pressed| egui::Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            };
            render(vec![key(egui::Key::Tab, true)]);
            render(vec![key(egui::Key::Tab, false)]);
            assert!(matches!(
                render(vec![key(egui::Key::Enter, true)]).0,
                Some(Page::Software)
            ));
            render(vec![key(egui::Key::Enter, false)]);
            let last = bounds[2];
            let pos = egui::pos2(
                (last.x0 + last.x1) as f32 / 2.0,
                (last.y0 + last.y1) as f32 / 2.0,
            );
            let click = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            render(vec![egui::Event::PointerMoved(pos), click(true)]);
            assert!(matches!(
                render(vec![click(false)]).0,
                Some(Page::Maintenance)
            ));
        }
    }
}
