use super::{Page, palette};
use eframe::egui::{self, Color32, RichText, Stroke};

#[derive(Clone, Copy)]
pub(super) enum Icon {
    Updates,
    Search,
    Terminal,
    Backup,
    Globe,
    Layers,
    Code,
    Transfer,
    Box,
    Sliders,
    Power,
    Drive,
    Grid,
    Tools,
    List,
    History,
    Pulse,
    Link,
    Help,
    Info,
    Right,
    Down,
}

impl Page {
    pub(super) fn icon(self) -> Icon {
        match self {
            Self::Updates => Icon::Updates,
            Self::Environment => Icon::Terminal,
            Self::Backup => Icon::Backup,
            Self::Network => Icon::Globe,
            Self::Recipes => Icon::Layers,
            Self::Developer => Icon::Code,
            Self::Migration => Icon::Transfer,
            Self::Compatibility | Self::Software => Icon::Box,
            Self::Workbench | Self::Settings => Icon::Sliders,
            Self::Power => Icon::Power,
            Self::Storage => Icon::Drive,
            Self::Features => Icon::Grid,
            Self::Maintenance => Icon::Tools,
            Self::Plan => Icon::List,
            Self::Recovery => Icon::History,
            Self::Status => Icon::Pulse,
            Self::Sources => Icon::Link,
            Self::Help => Icon::Help,
            Self::About => Icon::Info,
        }
    }
}

impl Icon {
    pub(super) fn atom(self, size: f32, color: Color32) -> egui::Atom<'static> {
        egui::Atom::paint(egui::Vec2::splat(size), move |ui, args| {
            self.paint(ui.painter(), args.rect, color);
        })
    }

    pub(super) fn show(self, ui: &mut egui::Ui, size: f32, color: Color32) {
        let (rect, _) = ui.allocate_exact_size(egui::Vec2::splat(size), egui::Sense::hover());
        self.paint(ui.painter(), rect, color);
    }

    pub(super) fn paint(self, painter: &egui::Painter, rect: egui::Rect, color: Color32) {
        let unit = rect.width().min(rect.height()) / 24.0;
        let point =
            |(x, y): (u8, u8)| rect.min + egui::vec2(f32::from(x) * unit, f32::from(y) * unit);
        let stroke = Stroke::new((1.7 * unit).max(1.0), color);
        let line = |points: &[(u8, u8)]| {
            painter.add(egui::Shape::line(
                points.iter().copied().map(point).collect(),
                stroke,
            ));
        };
        let circle = |center, radius: f32| {
            painter.circle_stroke(point(center), radius * unit, stroke);
        };
        let outline = |from, to| {
            painter.rect_stroke(
                egui::Rect::from_two_pos(point(from), point(to)),
                2,
                stroke,
                egui::StrokeKind::Middle,
            );
        };
        match self {
            Self::Search => {
                circle((10, 10), 6.5);
                line(&[(15, 15), (21, 21)]);
            }
            Self::Right => line(&[(9, 5), (16, 12), (9, 19)]),
            Self::Down => line(&[(5, 9), (12, 16), (19, 9)]),
            Self::Updates => {
                line(&[(3, 10), (5, 6), (9, 4), (14, 4), (18, 6), (21, 10)]);
                line(&[(21, 4), (21, 10), (15, 10)]);
                line(&[(21, 14), (19, 18), (15, 20), (10, 20), (6, 18), (3, 14)]);
                line(&[(3, 20), (3, 14), (9, 14)]);
            }
            Self::Terminal => {
                outline((2, 4), (22, 20));
                line(&[(6, 9), (9, 12), (6, 15)]);
                line(&[(13, 15), (18, 15)]);
            }
            Self::Backup => {
                outline((3, 4), (21, 9));
                outline((5, 9), (19, 20));
                line(&[(10, 13), (14, 13)]);
            }
            Self::Globe => {
                circle((12, 12), 9.0);
                line(&[
                    (12, 3),
                    (8, 7),
                    (7, 12),
                    (8, 17),
                    (12, 21),
                    (16, 17),
                    (17, 12),
                    (16, 7),
                    (12, 3),
                ]);
                line(&[(3, 12), (21, 12)]);
            }
            Self::Layers => {
                line(&[(2, 8), (12, 3), (22, 8), (12, 13), (2, 8)]);
                line(&[(3, 13), (12, 18), (21, 13)]);
                line(&[(4, 17), (12, 21), (20, 17)]);
            }
            Self::Code => {
                line(&[(7, 7), (2, 12), (7, 17)]);
                line(&[(17, 7), (22, 12), (17, 17)]);
                line(&[(14, 4), (10, 20)]);
            }
            Self::Transfer => {
                line(&[(3, 7), (20, 7), (16, 3)]);
                line(&[(21, 17), (4, 17), (8, 21)]);
            }
            Self::Box => {
                line(&[
                    (3, 7),
                    (12, 3),
                    (21, 7),
                    (21, 17),
                    (12, 22),
                    (3, 17),
                    (3, 7),
                    (12, 12),
                    (21, 7),
                ]);
                line(&[(12, 12), (12, 22)]);
            }
            Self::Sliders => {
                line(&[(3, 7), (7, 7)]);
                circle((10, 7), 3.0);
                line(&[(13, 7), (21, 7)]);
                line(&[(3, 17), (12, 17)]);
                circle((15, 17), 3.0);
                line(&[(18, 17), (21, 17)]);
            }
            Self::Power => {
                line(&[
                    (13, 2),
                    (4, 14),
                    (11, 14),
                    (10, 22),
                    (20, 10),
                    (13, 10),
                    (13, 2),
                ]);
            }
            Self::Drive => {
                outline((3, 13), (21, 20));
                line(&[(3, 14), (6, 5), (18, 5), (21, 14)]);
                line(&[(15, 17), (18, 17)]);
            }
            Self::Grid => {
                for (x, y) in [(3, 3), (14, 3), (3, 14), (14, 14)] {
                    outline((x, y), (x + 7, y + 7));
                }
            }
            Self::Tools => {
                line(&[
                    (14, 4),
                    (11, 7),
                    (11, 11),
                    (3, 18),
                    (6, 21),
                    (14, 13),
                    (18, 13),
                    (21, 10),
                    (21, 7),
                    (17, 10),
                    (14, 7),
                    (17, 3),
                    (14, 4),
                ]);
            }
            Self::List => {
                for y in [6, 12, 18] {
                    line(&[(3, y), (5, y)]);
                    line(&[(9, y), (21, y)]);
                }
            }
            Self::History => {
                line(&[(3, 4), (3, 10), (9, 10)]);
                line(&[
                    (3, 10),
                    (6, 5),
                    (11, 3),
                    (16, 4),
                    (20, 8),
                    (21, 13),
                    (19, 18),
                    (14, 21),
                    (9, 21),
                    (5, 18),
                ]);
                line(&[(12, 7), (12, 13), (16, 15)]);
            }
            Self::Pulse => line(&[(2, 13), (7, 13), (10, 5), (14, 19), (17, 11), (22, 11)]),
            Self::Link => {
                line(&[(10, 9), (14, 5), (18, 4), (21, 7), (20, 11), (16, 15)]);
                line(&[(14, 15), (10, 19), (6, 20), (3, 17), (4, 13), (8, 9)]);
                line(&[(8, 16), (16, 8)]);
            }
            Self::Help | Self::Info => {
                circle((12, 12), 9.0);
                if matches!(self, Self::Help) {
                    line(&[
                        (9, 9),
                        (10, 7),
                        (13, 7),
                        (15, 9),
                        (15, 11),
                        (12, 13),
                        (12, 14),
                    ]);
                    painter.circle_filled(point((12, 17)), stroke.width, color);
                } else {
                    painter.circle_filled(point((12, 8)), stroke.width, color);
                    line(&[(12, 11), (12, 17)]);
                }
            }
        }
    }
}

pub(super) fn navigation_button(
    ui: &mut egui::Ui,
    page: Page,
    active: bool,
    width: f32,
) -> egui::Response {
    let colors = palette();
    let ink = if active {
        colors.rail_text
    } else {
        colors.rail_muted
    };
    let button = egui::Button::new((
        page.icon()
            .atom(16.0, if active { colors.rail_marker } else { ink }),
        RichText::new(page.title()).size(13.0).color(ink),
        egui::Atom::grow(),
    ))
    .selected(active)
    .gap(5.0)
    .truncate()
    .frame_when_inactive(active)
    .corner_radius(7);
    let button = if active {
        button.fill(colors.rail_active).stroke(Stroke::NONE)
    } else {
        button
    };
    let response = ui.add_sized([width, 31.0], button);
    if active {
        let start = response.rect.left_center() + egui::vec2(1.5, -6.0);
        ui.painter().line_segment(
            [start, start + egui::vec2(0.0, 12.0)],
            Stroke::new(2.5, colors.rail_marker),
        );
    }
    if response.has_focus() {
        ui.painter().rect_stroke(
            response.rect,
            7,
            Stroke::new(1.5, colors.rail_marker),
            egui::StrokeKind::Inside,
        );
    }
    response.on_hover_text(page.title())
}
