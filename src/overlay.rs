//! In-game overlay: a borderless, transparent, always-on-top window laid exactly over Valorant's.
//!
//! Nothing is injected into the game. That covers Windowed, Windowed Fullscreen, and Fullscreen
//! with Windows' fullscreen optimizations on (the default), where the "exclusive" game is really
//! composited like any other window. Only true exclusive fullscreen can't be drawn over; it is
//! detected and explained in the main window.
//!
//! * Agent select: a compact box under each teammate's card; the detail card opens to the right
//!   of the card row.
//! * Loading screen: a box on every player's banner; the detail card opens toward the centre.
//! * Live match: hidden until the hotkey shows a centred scoreboard.
//! * After a match: the match report for a few seconds; the hotkey brings it back.
//!
//! Input: the overlay starts click-through. The hotkey makes it clickable (showing it if hidden)
//! and back; while clickable a toolbar offers Hide, and boxes open a detail card. The window is
//! clipped (`SetWindowRgn`) to what it draws, so the rest of the screen stays the game's, and it
//! never takes focus.
//!
//! While hidden, the window doesn't exist, so the game keeps its direct path to the display.

use std::time::{Duration, Instant};

use eframe::egui::{self, Align2, Color32, Id, Pos2, Rect, RichText, Sense, Vec2, ViewportCommand, ViewportId};

use crate::config::OverlayConfig;
use crate::details::CARD_WIDTH;
use crate::model::{Fetch, IconKey, RankProfile, Side, Slot, Status};
use crate::win32::{self, GameWindow, Hotkey};
use crate::{App, Columns, PlayerInfo, impact_label, party_dot};

/// The screen that positions and sizes below were measured on.
const REFERENCE: Vec2 = Vec2::new(1920.0, 1080.0);
/// Text keeps at least this fraction of its 1080p size, to stay legible at e.g. 1280×960.
const MIN_TEXT_SCALE: f32 = 0.85;
/// How often a wanted overlay re-checks the game's window and gets back on top of it.
const TRACK_INTERVAL: Duration = Duration::from_millis(500);
/// How long the match report stays up on its own.
const REPORT_POPUP: Duration = Duration::from_secs(20);

/// Loading-screen box: fits inside a player's 405×114 banner.
const LOADING_BOX: Vec2 = Vec2::new(250.0, 58.0);
/// Agent-select box: one 126 px card wide, with room for both lines and the frame.
const AGENT_BOX: Vec2 = Vec2::new(126.0, 44.0);
const BADGE: f32 = 24.0;
/// Just above the tallest the detail card gets at 1080p, with every section filled in.
const CARD_HEIGHT: f32 = 1100.0;
const INTERACTIVE_TITLE: &str = "vltracker overlay (interactive)";
const PASSTHROUGH_TITLE: &str = "vltracker overlay";
const ACCENT: Color32 = Color32::from_rgb(240, 200, 80);

/// Shown in the main window when the overlay can't be drawn.
pub const EXCLUSIVE_NOTICE: &str = "Valorant is in exclusive fullscreen, which hides the overlay. Untick \"Disable \
     fullscreen optimizations\" in the Compatibility properties of VALORANT-Win64-Shipping.exe (or turn the \
     optimizations back on if a tweak disabled them system-wide), or switch to Windowed Fullscreen.";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Layout {
    AgentSelect,
    Loading,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Calibrate(Layout),
    Boxes(Layout),
    Scoreboard,
    Report,
}

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
enum Visibility {
    #[default]
    Hidden,
    /// Shown; mouse input goes to the game.
    ClickThrough,
    /// Shown with a toolbar; boxes open detail cards.
    Clickable,
}

/// Maps the 1920×1080 reference layout onto the game's window. Valorant scales its interface
/// uniformly to fit, so other aspect ratios leave free space that the layout is aligned within
/// instead of being stretched across.
#[derive(Clone, Copy, Debug)]
struct Canvas {
    /// Window size in points.
    size: Vec2,
    /// Points per reference pixel. Independent of Windows' display scaling, which the game ignores.
    scale: f32,
    /// Same for text and the panels sized by it, with a legibility floor.
    text: f32,
}

impl Canvas {
    fn new(size_px: Vec2, pixels_per_point: f32) -> Self {
        let scale = (size_px.x / REFERENCE.x).min(size_px.y / REFERENCE.y);
        Self {
            size: size_px / pixels_per_point,
            scale: scale / pixels_per_point,
            text: scale.max(MIN_TEXT_SCALE) / pixels_per_point,
        }
    }

    /// Top-left of the reference layout: centred, except that agent select hugs the bottom edge.
    fn origin(self, layout: Layout) -> Pos2 {
        let free = self.size - REFERENCE * self.scale;
        match layout {
            Layout::AgentSelect => Pos2::new(free.x / 2.0, free.y),
            Layout::Loading => Pos2::new(free.x / 2.0, free.y / 2.0),
        }
    }

    fn to_screen(self, anchor: [f32; 2], layout: Layout) -> Pos2 {
        self.origin(layout) + Vec2::from(anchor) * REFERENCE * self.scale
    }

    /// Inverse of `to_screen`, kept on screen.
    fn to_anchor(self, pos: Pos2, layout: Layout) -> [f32; 2] {
        let pos = pos.clamp(Pos2::ZERO, self.size.to_pos2());
        ((pos - self.origin(layout)) / (REFERENCE * self.scale)).into()
    }

    /// Sizes a `Ui`'s text and spacing for a box that must fit the game's own cards.
    fn style_box(self, ui: &mut egui::Ui) {
        scale_style(ui, self.scale, self.text);
    }

    /// Same for free-standing panels, which grow with their text.
    fn style_panel(self, ui: &mut egui::Ui) {
        scale_style(ui, self.text, self.text);
    }
}

fn scale_style(ui: &mut egui::Ui, spacing: f32, text: f32) {
    let style = ui.style_mut();
    for font in style.text_styles.values_mut() {
        font.size *= text;
    }
    style.spacing.item_spacing *= spacing;
    style.spacing.button_padding *= spacing;
    style.spacing.interact_size *= spacing;
}

#[derive(Default)]
pub struct OverlayState {
    visibility: Visibility,
    calibrating: Option<Layout>,
    /// Player whose detail card is open.
    expanded: Option<String>,
    /// The overlay viewport is currently shown.
    open: bool,
    /// Native window of the current overlay viewport, once found and styled.
    window: Option<(ViewportId, isize)>,
    /// Last hit region applied, in client pixels.
    region: Option<Vec<[i32; 4]>>,
    /// The game's window when last checked.
    tracked: Option<(Instant, Option<GameWindow>)>,
    /// Valorant was in exclusive fullscreen when last seen in front.
    exclusive: bool,
    /// When a match report shown on its own goes away.
    popup_until: Option<Instant>,
}

impl OverlayState {
    /// Agent select and the loading screen show the overlay click-through; anything else hides it.
    pub fn on_status(&mut self, status: Status) {
        self.visibility = match status {
            Status::AgentSelect | Status::Loading => Visibility::ClickThrough,
            _ => Visibility::Hidden,
        };
        self.expanded = None;
        self.popup_until = None;
    }

    /// Shows the match report click-through for a few seconds.
    pub fn pop_up_report(&mut self) {
        self.visibility = Visibility::ClickThrough;
        self.popup_until = Some(Instant::now() + REPORT_POPUP);
    }

    pub fn expire_popup(&mut self, now: Instant) {
        if self.popup_until.is_some_and(|until| now >= until) {
            self.popup_until = None;
            self.visibility = Visibility::Hidden;
        }
    }

    pub(crate) fn is_calibrating(&self) -> bool {
        self.calibrating.is_some()
    }

    pub fn blocked_by_exclusive_fullscreen(&self) -> bool {
        self.exclusive
    }

    /// The hotkey: hidden or click-through → clickable; clickable → click-through. In a live match
    /// there is no cursor mid-round, and in the menus the report covers the screen's centre, so
    /// there clickable → hidden instead.
    fn toggle_clickable(&mut self, status: Status) {
        self.visibility = match (self.visibility, status) {
            (Visibility::Clickable, Status::LiveMatch | Status::InMenu) => Visibility::Hidden,
            (Visibility::Clickable, _) => Visibility::ClickThrough,
            _ => Visibility::Clickable,
        };
        self.popup_until = None;
        if self.visibility != Visibility::Clickable {
            self.expanded = None;
        }
    }

    fn hide(&mut self) {
        self.visibility = Visibility::Hidden;
        self.expanded = None;
    }

    /// Forgets the native window, which goes away once the viewport is no longer requested.
    fn close(&mut self) {
        self.open = false;
        self.window = None;
    }

    /// The game's window, and whether it was just re-checked.
    fn track_game(&mut self) -> (Option<GameWindow>, bool) {
        if let Some((at, game)) = self.tracked
            && at.elapsed() < TRACK_INTERVAL / 2
        {
            return (game, false);
        }
        let game = win32::game_window(self.window.map(|(_, hwnd)| hwnd));
        // Alt-tabbing out ends exclusive mode, so only trust what the game in front says.
        if game.is_some_and(|g| g.in_front) {
            self.exclusive = win32::exclusive_fullscreen();
        }
        self.tracked = Some((Instant::now(), game));
        (game, true)
    }
}

fn panel_frame(scale: f32) -> egui::Frame {
    egui::Frame::NONE
        .fill(Color32::from_black_alpha(215))
        .stroke(egui::Stroke::new(1.0, Color32::from_white_alpha(28)))
        .corner_radius(6.0 * scale)
        .inner_margin(8.0 * scale)
}

/// Player boxes get an accent border while clickable.
fn box_frame(layout: Layout, clickable: bool, scale: f32) -> egui::Frame {
    let frame = match layout {
        Layout::AgentSelect => panel_frame(scale).inner_margin(4.0 * scale).corner_radius(4.0 * scale),
        Layout::Loading => panel_frame(scale),
    };
    if clickable { frame.stroke(egui::Stroke::new(1.0, ACCENT.gamma_multiply(0.7))) } else { frame }
}

fn box_size(layout: Layout) -> Vec2 {
    match layout {
        Layout::AgentSelect => AGENT_BOX,
        Layout::Loading => LOADING_BOX,
    }
}

impl App {
    /// Whether the hotkey has anything to show right now.
    pub(crate) fn overlay_has_content(&self) -> bool {
        self.roster.is_some() || (self.status == Status::InMenu && self.report.is_some())
    }

    pub(crate) fn on_hotkey(&mut self, key: Hotkey) {
        match key {
            Hotkey::Toggle => {
                if self.overlay.calibrating.is_none() && self.overlay_has_content() {
                    self.overlay.toggle_clickable(self.status);
                }
            }
            Hotkey::Calibrate => self.toggle_calibration(),
        }
    }

    fn toggle_calibration(&mut self) {
        if self.overlay.calibrating.take().is_some() {
            self.save_config();
        } else {
            let layout = if self.status == Status::Loading { Layout::Loading } else { Layout::AgentSelect };
            self.overlay.calibrating = Some(layout);
        }
    }

    fn overlay_mode(&self) -> Option<Mode> {
        if let Some(layout) = self.overlay.calibrating {
            return Some(Mode::Calibrate(layout));
        }
        if self.overlay.visibility == Visibility::Hidden {
            return None;
        }
        match self.status {
            Status::InMenu => self.report.is_some().then_some(Mode::Report),
            _ if self.roster.is_none() => None,
            Status::AgentSelect => Some(Mode::Boxes(Layout::AgentSelect)),
            Status::Loading => Some(Mode::Boxes(Layout::Loading)),
            Status::LiveMatch => Some(Mode::Scoreboard),
            Status::WaitingForClient => None,
        }
    }

    /// Called from `App::logic`. eframe skips `App::ui`, which opens the overlay, while the main
    /// window is minimized and has no visible child window. Ask for a hidden frame to open it;
    /// from then on the overlay itself keeps `ui` running.
    pub(crate) fn open_overlay_while_minimized(&self, ctx: &egui::Context) {
        if self.overlay.open || !main_window_minimized(ctx) || self.overlay_mode().is_none() {
            return;
        }
        // Wanted but not open: the game is covered or can't be drawn over. Keep checking.
        if self.overlay.tracked.is_some_and(|(at, _)| at.elapsed() < TRACK_INTERVAL) {
            ctx.request_repaint_after(TRACK_INTERVAL);
        } else {
            ctx.send_viewport_cmd(ViewportCommand::RequestPaintWhileHidden);
        }
    }

    /// Called every frame from the main window; creates, updates, or drops the overlay window.
    pub(crate) fn show_overlay(&mut self, ctx: &egui::Context) {
        let Some(mode) = self.overlay_mode() else { return self.overlay.close() };
        // The game doesn't tell us when it moves, resizes, or goes behind another window.
        ctx.request_repaint_after(TRACK_INTERVAL);
        let (game, checked) = self.overlay.track_game();
        let calibrating = matches!(mode, Mode::Calibrate(_));
        let drawable = match game {
            Some(g) => (g.in_front || calibrating) && !self.overlay.exclusive,
            // Without a window to follow, assume the primary monitor. The report shows up on its
            // own, so not after the game has been closed.
            None => mode != Mode::Report || cfg!(not(windows)),
        };
        if !drawable {
            return self.overlay.close();
        }
        self.overlay.open = true;

        let interactive = calibrating || self.overlay.visibility == Visibility::Clickable;
        let title = if interactive { INTERACTIVE_TITLE } else { PASSTHROUGH_TITLE };
        // Separate viewports per input mode: winit rewrites the window's extended style whenever its
        // flags change, so the click-through setting is fixed at creation instead of toggled.
        let id = ViewportId::from_hash_of(title);

        // Known once the overlay's window exists; its monitor may be scaled differently from ours.
        let own_scaling = ctx.input(|i| i.raw.viewports.get(&id).and_then(|v| v.native_pixels_per_point));
        let ppp = own_scaling.map_or_else(|| ctx.pixels_per_point(), |s| s * ctx.zoom_factor());
        // A minimized game has an empty client area.
        let rect = game.map(|g| g.rect).filter(|r| r[2] > 0 && r[3] > 0).or_else(win32::primary_monitor);
        let (origin, size) = match rect {
            Some([x, y, w, h]) => (Pos2::new(x as f32, y as f32), Vec2::new(w as f32, h as f32)),
            None => (Pos2::ZERO, ctx.input(|i| i.viewport().monitor_size).map_or(REFERENCE, |s| s * ppp)),
        };

        let builder = egui::ViewportBuilder::default()
            .with_title(title)
            .with_decorations(false)
            .with_transparent(true)
            .with_resizable(false)
            .with_taskbar(false)
            .with_active(false)
            .with_window_level(egui::WindowLevel::AlwaysOnTop)
            .with_position(origin / ppp)
            .with_inner_size(size / ppp)
            .with_mouse_passthrough(!interactive);

        // While the main window is minimized, eframe can only create the window of a deferred
        // viewport; showing an immediate one without a window panics. Start with an empty deferred
        // viewport and draw into its window from the next frame on.
        if own_scaling.is_none() && main_window_minimized(ctx) {
            ctx.show_viewport_deferred(id, builder, |_, _| {});
            ctx.request_repaint();
            return;
        }

        ctx.show_viewport_immediate(id, builder, |ui, _| {
            let ctx = ui.ctx();
            let found = self.style_overlay_window(ctx, id, title, interactive);
            // In physical pixels: the builder above converts through the scaling of whichever
            // monitor the window happened to open on.
            if (found || checked)
                && let (Some((_, hwnd)), Some(rect)) = (self.overlay.window, rect)
            {
                win32::place_on_top(hwnd, rect);
            }
            let canvas = Canvas::new(size, ctx.pixels_per_point());
            let rects = match mode {
                Mode::Calibrate(layout) => {
                    self.draw_calibration(ctx, layout, canvas);
                    None
                }
                Mode::Boxes(layout) => Some(self.draw_boxes(ctx, layout, canvas, interactive)),
                Mode::Scoreboard => Some(vec![self.draw_scoreboard(ctx, canvas)]),
                Mode::Report => Some(vec![self.draw_report(ctx, canvas, interactive)]),
            };
            let rects = rects.map(|mut rects| {
                if interactive {
                    rects.push(self.draw_toolbar(ctx, canvas));
                }
                rects
            });
            self.apply_region(ctx, rects);
        });
    }

    /// Returns whether the native window was found just now.
    fn style_overlay_window(&mut self, ctx: &egui::Context, id: ViewportId, title: &str, interactive: bool) -> bool {
        if self.overlay.window.is_some_and(|(v, _)| v == id) {
            return false;
        }
        let Some(hwnd) = win32::find_window(title) else {
            // The native window appears a frame after the viewport is requested.
            if cfg!(windows) {
                ctx.request_repaint();
            }
            return false;
        };
        if interactive {
            win32::set_no_activate(hwnd);
        }
        self.overlay.window = Some((id, hwnd));
        self.overlay.region = None;
        true
    }

    /// Clips the window to `rects` (points) so the rest of the screen stays the game's.
    fn apply_region(&mut self, ctx: &egui::Context, rects: Option<Vec<Rect>>) {
        let Some((_, hwnd)) = self.overlay.window else { return };
        let ppp = ctx.pixels_per_point();
        let px = rects.map(|rects| {
            rects
                .iter()
                .map(|r| {
                    let r = r.expand(2.0);
                    [
                        (r.min.x * ppp).floor() as i32,
                        (r.min.y * ppp).floor() as i32,
                        (r.max.x * ppp).ceil() as i32,
                        (r.max.y * ppp).ceil() as i32,
                    ]
                })
                .collect::<Vec<_>>()
        });
        if self.overlay.region != px {
            win32::set_region(hwnd, px.as_deref());
            self.overlay.region = px;
        }
    }

    /// Hide button and a reminder of the hotkey; shown while the overlay is clickable.
    fn draw_toolbar(&mut self, ctx: &egui::Context, canvas: Canvas) -> Rect {
        let boxes = matches!(self.status, Status::AgentSelect | Status::Loading);
        let resp = egui::Area::new(Id::unique("overlay_toolbar"))
            .anchor(Align2::CENTER_TOP, Vec2::new(0.0, 8.0 * canvas.text))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                canvas.style_panel(ui);
                panel_frame(canvas.text).inner_margin(6.0 * canvas.text).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("vltracker").strong().color(ACCENT));
                        if boxes {
                            ui.label(RichText::new("click a player for details").weak());
                        }
                        if ui.button("Hide").clicked() {
                            self.overlay.hide();
                        }
                        let action = if boxes { "click-through" } else { "hide" };
                        ui.label(RichText::new(format!("{}: {action}", self.config.overlay.hotkey)).small().weak());
                    });
                })
            });
        resp.response.rect
    }

    /// Player boxes for agent select (allies under their cards) or the loading screen (everyone on
    /// their banner), plus the open detail card.
    fn draw_boxes(&mut self, ctx: &egui::Context, layout: Layout, canvas: Canvas, clickable: bool) -> Vec<Rect> {
        let cfg = &self.config.overlay;
        let groups = match layout {
            Layout::AgentSelect => vec![(self.screen_order(Side::Ally, true), cfg.agent_select.clone())],
            Layout::Loading => vec![
                (self.screen_order(Side::Ally, false), cfg.loading_ally.clone()),
                (self.screen_order(Side::Enemy, false), cfg.loading_enemy.clone()),
            ],
        };
        let card_anchor = canvas.to_screen(cfg.agent_select_card, layout);
        let mut rects = Vec::new();
        let mut open = None;
        for (g, (slots, anchors)) in groups.into_iter().enumerate() {
            for (i, (slot, anchor)) in slots.iter().zip(&anchors).enumerate() {
                let resp = egui::Area::new(Id::unique(("overlay_box", layout == Layout::Loading, g, i)))
                    .current_pos(canvas.to_screen(*anchor, layout))
                    .interactable(clickable)
                    .sense(if clickable { Sense::click() } else { Sense::hover() })
                    .order(egui::Order::Foreground)
                    .show(ctx, |ui| {
                        canvas.style_box(ui);
                        box_frame(layout, clickable, canvas.scale).show(ui, |ui| match layout {
                            Layout::AgentSelect => self.compact_box(ui, slot, canvas),
                            Layout::Loading => self.stat_box(ui, slot, canvas),
                        })
                    });
                let rect = resp.response.rect;
                if clickable && !slot.hidden && resp.response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    let was_open = self.overlay.expanded.as_deref() == Some(slot.puuid.as_str());
                    self.overlay.expanded = (!was_open).then(|| slot.puuid.clone());
                }
                if self.overlay.expanded.as_deref() == Some(slot.puuid.as_str()) {
                    open = Some((slot.clone(), rect));
                }
                rects.push(rect);
            }
        }

        if let Some((slot, rect)) = open {
            let gap = Vec2::new(8.0 * canvas.scale, 0.0);
            // Below ~850 px of height the legible text size would push the card off screen.
            let scale = canvas.text.min(canvas.size.y / CARD_HEIGHT);
            let (pos, pivot) = match layout {
                Layout::AgentSelect => (card_anchor, Align2::LEFT_BOTTOM),
                // Open toward the centre of the screen, beside the box.
                Layout::Loading if rect.center().x < canvas.size.x / 2.0 => (rect.right_top() + gap, Align2::LEFT_TOP),
                Layout::Loading => (rect.left_top() - gap, Align2::RIGHT_TOP),
            };
            let card = egui::Area::new(Id::unique("detail_card"))
                .current_pos(pos)
                .pivot(pivot)
                .constrain(true)
                .order(egui::Order::Foreground)
                .show(ctx, |ui| {
                    scale_style(ui, scale, scale);
                    panel_frame(scale).show(ui, |ui| self.detail_card(ui, &slot.puuid, scale))
                });
            rects.push(card.response.rect);
        }
        rects
    }

    fn draw_scoreboard(&mut self, ctx: &egui::Context, canvas: Canvas) -> Rect {
        let resp = egui::Area::new(Id::unique("scoreboard"))
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .interactable(false)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                canvas.style_panel(ui);
                panel_frame(canvas.text).inner_margin(14.0 * canvas.text).show(ui, |ui| {
                    let ffa = self.roster.as_ref().is_some_and(|r| r.ffa);
                    let (allies, enemies) = (self.ordered_slots(Side::Ally), self.ordered_slots(Side::Enemy));
                    let groups: &[(&str, &[Slot])] = if ffa {
                        &[("Players", &allies)]
                    } else {
                        &[("My Team", &allies), ("Enemy Team", &enemies)]
                    };
                    self.grouped_grid(ui, "scoreboard_grid", groups, Columns::Scoreboard, canvas.text);
                });
            });
        resp.response.rect
    }

    fn draw_report(&mut self, ctx: &egui::Context, canvas: Canvas, clickable: bool) -> Rect {
        let resp = egui::Area::new(Id::unique("match_report"))
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .interactable(clickable)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                canvas.style_panel(ui);
                panel_frame(canvas.text)
                    .inner_margin(14.0 * canvas.text)
                    .show(ui, |ui| self.report_card(ui, "overlay_report", canvas.text));
            });
        resp.response.rect
    }

    fn draw_calibration(&mut self, ctx: &egui::Context, layout: Layout, canvas: Canvas) {
        egui::Area::new(Id::unique("calibration_bar"))
            .anchor(Align2::CENTER_TOP, Vec2::new(0.0, 40.0 * canvas.text))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                canvas.style_panel(ui);
                panel_frame(canvas.text).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Overlay calibration").strong());
                        ui.label(RichText::new("drag each box beside its player").weak());
                        ui.separator();
                        if ui.selectable_label(layout == Layout::AgentSelect, "Agent select").clicked() {
                            self.overlay.calibrating = Some(Layout::AgentSelect);
                        }
                        if ui.selectable_label(layout == Layout::Loading, "Loading screen").clicked() {
                            self.overlay.calibrating = Some(Layout::Loading);
                        }
                        ui.separator();
                        if ui.button("Reset").clicked() {
                            let defaults = OverlayConfig::default();
                            let cfg = &mut self.config.overlay;
                            match layout {
                                Layout::AgentSelect => {
                                    cfg.agent_select = defaults.agent_select;
                                    cfg.agent_select_card = defaults.agent_select_card;
                                }
                                Layout::Loading => {
                                    cfg.loading_ally = defaults.loading_ally;
                                    cfg.loading_enemy = defaults.loading_enemy;
                                }
                            }
                        }
                        let done = format!("Save ({})", self.config.overlay.calibrate_hotkey);
                        if ui.button(done).clicked() {
                            self.toggle_calibration();
                        }
                    });
                });
            });

        let size = box_size(layout);
        let cfg = &mut self.config.overlay;
        let groups: Vec<(&str, &mut Vec<[f32; 2]>)> = match layout {
            Layout::AgentSelect => vec![("Teammate", &mut cfg.agent_select)],
            Layout::Loading => vec![("Ally", &mut cfg.loading_ally), ("Enemy", &mut cfg.loading_enemy)],
        };
        for (label, anchors) in groups {
            for (i, anchor) in anchors.iter_mut().enumerate() {
                let text = format!("{label} {}", i + 1);
                drag_placeholder(ctx, ("calibrate_box", label, i), anchor, (canvas, layout), size, Align2::LEFT_TOP, &text);
            }
        }
        if layout == Layout::AgentSelect {
            let size = Vec2::new(CARD_WIDTH, 160.0);
            let anchor = &mut cfg.agent_select_card;
            drag_placeholder(ctx, "calibrate_card", anchor, (canvas, layout), size, Align2::LEFT_BOTTOM, "Detail card");
        }
    }

    /// Two-line box for the strip under an agent-select card: name and impact, then rank.
    fn compact_box(&mut self, ui: &mut egui::Ui, slot: &Slot, canvas: Canvas) {
        let inner = (AGENT_BOX - Vec2::splat(8.0)) * canvas.scale;
        ui.set_min_size(inner);
        ui.set_max_width(inner.x);
        ui.spacing_mut().item_spacing = Vec2::new(4.0, 1.0) * canvas.scale;
        if slot.hidden {
            ui.label(RichText::new("Hidden player").small().italics().weak());
            return;
        }
        let info = self.players.get(&slot.puuid);
        let name = info.and_then(|p| p.riot_id.as_deref()).map_or("…", |id| id.split('#').next().unwrap_or(id));
        let rating = match info.map(|p| &p.impact) {
            Some(Fetch::Ready(i)) => RichText::new(format!("{:.2}", i.rating)).strong().color(impact_label(i.rating).1),
            Some(Fetch::Unavailable(_)) => RichText::new("—").weak(),
            Some(Fetch::Pending) | None => RichText::new("…").weak(),
        };
        let party = self.parties.get(&slot.puuid).copied();
        // Name truncates to leave room for the rating; the row stays one line tall.
        egui::Sides::new().shrink_left().truncate().show(
            ui,
            |ui| {
                party_dot(ui, party, canvas.scale);
                ui.label(RichText::new(name).small().strong())
            },
            |ui| ui.label(rating.small()),
        );
        let rank = info.map(|p| p.rank.clone()).unwrap_or_default();
        ui.add(egui::Label::new(RichText::new(self.short_rank(&rank)).small().weak()).truncate());
    }

    /// Compact per-player box: rank badge, name, rank, and headline stats.
    fn stat_box(&mut self, ui: &mut egui::Ui, slot: &Slot, canvas: Canvas) {
        let inner = (LOADING_BOX - Vec2::splat(16.0)) * canvas.scale;
        ui.set_min_size(inner);
        ui.set_max_width(inner.x);
        if slot.hidden {
            ui.label(RichText::new("Hidden player").italics().weak());
            ui.label(RichText::new("profile not looked up").small().weak());
            return;
        }
        let info = self.players.get(&slot.puuid);
        let rank = info.map(|p| p.rank.clone()).unwrap_or_default();
        let badge = match &rank {
            Fetch::Ready(r) => self.icon(IconKey::Rank(r.current.tier)),
            _ => None,
        };
        let info = self.players.get(&slot.puuid);
        let party = self.parties.get(&slot.puuid).copied();
        ui.horizontal(|ui| {
            let badge_size = Vec2::splat(BADGE * canvas.scale);
            match badge {
                Some(tex) => ui.add(egui::Image::new(egui::load::SizedTexture::new(tex, badge_size))),
                None => ui.allocate_exact_size(badge_size, Sense::hover()).1,
            };
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    party_dot(ui, party, canvas.scale);
                    // Long names truncate instead of widening the box past the banner.
                    let name = info.and_then(|p| p.riot_id.as_deref()).unwrap_or("…");
                    ui.add(egui::Label::new(RichText::new(name).strong()).truncate());
                });
                ui.add(egui::Label::new(RichText::new(self.rank_text(&rank)).small()).truncate());
            });
        });
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0 * canvas.scale;
            match info.map(|p| &p.impact) {
                Some(Fetch::Ready(i)) => {
                    let (_, color) = impact_label(i.rating);
                    ui.label(RichText::new(format!("Impact {:.2}", i.rating)).small().strong().color(color));
                }
                Some(Fetch::Unavailable(_)) => {
                    ui.label(RichText::new("Impact —").small().weak());
                }
                Some(Fetch::Pending) | None => {
                    ui.label(RichText::new("Impact …").small().weak());
                }
            }
            ui.add(egui::Label::new(RichText::new(stats_line(info)).small()).truncate());
        });
    }

    /// Players on one side in the order Valorant draws them: the server's roster order, with the
    /// local player moved to the middle card in agent select. (Matches the reference screenshots;
    /// each box shows the player's name so a different order would be obvious.)
    fn screen_order(&self, side: Side, center_self: bool) -> Vec<Slot> {
        let Some(roster) = &self.roster else { return Vec::new() };
        let mut slots: Vec<Slot> = roster.slots.iter().filter(|s| roster.ffa || s.side == side).cloned().collect();
        if roster.ffa && side == Side::Enemy {
            return Vec::new();
        }
        if center_self {
            move_self_to_middle(&mut slots);
        }
        slots
    }

    /// "Ascendant 1 · 45 RR" → "Asc 1 · 45 RR" for the narrow agent-select box.
    fn short_rank(&self, rank: &Fetch<RankProfile>) -> String {
        match rank {
            Fetch::Ready(p) if p.current.tier > 0 => {
                let name = self.tier_label(p.current.tier);
                let short = match name.split_once(' ') {
                    Some((tier, div)) => format!("{} {div}", tier.chars().take(3).collect::<String>()),
                    None => name,
                };
                format!("{short} · {} RR", p.current.rr)
            }
            other => self.rank_text(other),
        }
    }

    /// Slots on one side, local player first. FFA lobbies list everyone once, under `Ally`.
    fn ordered_slots(&self, side: Side) -> Vec<Slot> {
        let Some(roster) = &self.roster else { return Vec::new() };
        if roster.ffa && side == Side::Enemy {
            return Vec::new();
        }
        let mut slots: Vec<Slot> = roster.slots.iter().filter(|s| roster.ffa || s.side == side).cloned().collect();
        slots.sort_by_key(|s| !s.is_self);
        slots
    }
}

/// Minimized windows get no UI pass of their own (see `App::open_overlay_while_minimized`).
fn main_window_minimized(ctx: &egui::Context) -> bool {
    ctx.input(|i| i.viewport().visible()) == Some(false)
}

fn stats_line(info: Option<&PlayerInfo>) -> String {
    match info.map(|p| &p.stats) {
        Some(Fetch::Ready(s)) => format!("· K/D {:.2} · HS {:.0}%", s.kd, s.hs_pct),
        Some(Fetch::Unavailable(reason)) => format!("· stats: {reason}"),
        Some(Fetch::Pending) | None => "· loading stats…".into(),
    }
}

/// Valorant draws the local player's card in the middle of the agent-select row.
fn move_self_to_middle(slots: &mut Vec<Slot>) {
    if let Some(i) = slots.iter().position(|s| s.is_self) {
        let me = slots.remove(i);
        slots.insert(slots.len() / 2, me);
    }
}

/// A draggable stand-in for calibration; writes the new position back to `anchor`.
fn drag_placeholder(
    ctx: &egui::Context,
    id: impl std::hash::Hash + std::fmt::Debug,
    anchor: &mut [f32; 2],
    (canvas, layout): (Canvas, Layout),
    size: Vec2,
    pivot: Align2,
    label: &str,
) {
    let resp = egui::Area::new(Id::unique(id))
        .current_pos(canvas.to_screen(*anchor, layout))
        .pivot(pivot)
        .movable(false)
        .sense(Sense::drag())
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            canvas.style_box(ui);
            let frame = panel_frame(canvas.scale).inner_margin(4.0 * canvas.scale).stroke(egui::Stroke::new(1.5, ACCENT));
            frame.show(ui, |ui| {
                let inner = (size - Vec2::splat(8.0)) * canvas.scale;
                ui.set_min_size(inner);
                ui.set_max_width(inner.x);
                ui.label(RichText::new(label).small().strong());
                ui.label(RichText::new("drag").small().weak());
            })
        });
    let delta = resp.response.drag_delta();
    if delta != Vec2::ZERO {
        // Clamp the whole box, not just its anchor, so it can't be parked partly off screen.
        let rect = resp.response.rect;
        let limit = (canvas.size - rect.size()).max(Vec2::ZERO).to_pos2();
        let min = (rect.min + delta).clamp(Pos2::ZERO, limit);
        let moved = Rect::from_min_size(min, rect.size());
        *anchor = canvas.to_anchor(pivot.pos_in_rect(&moved), layout);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkey_toggles_clickable_and_hide_is_separate() {
        let mut o = OverlayState::default();
        o.on_status(Status::AgentSelect);
        assert_eq!(o.visibility, Visibility::ClickThrough, "agent select shows the overlay click-through");
        o.toggle_clickable(Status::AgentSelect);
        assert_eq!(o.visibility, Visibility::Clickable);
        o.expanded = Some("p".into());
        o.toggle_clickable(Status::AgentSelect);
        assert_eq!((o.visibility, o.expanded.as_deref()), (Visibility::ClickThrough, None));
        o.toggle_clickable(Status::AgentSelect);
        o.hide();
        assert_eq!(o.visibility, Visibility::Hidden);
        o.toggle_clickable(Status::AgentSelect);
        assert_eq!(o.visibility, Visibility::Clickable, "the hotkey brings a hidden overlay back clickable");

        o.on_status(Status::LiveMatch);
        assert_eq!(o.visibility, Visibility::Hidden, "the match starts with the overlay hidden");
        o.toggle_clickable(Status::LiveMatch);
        assert_eq!(o.visibility, Visibility::Clickable);
        o.toggle_clickable(Status::LiveMatch);
        assert_eq!(o.visibility, Visibility::Hidden, "no click-through scoreboard left over the game");
    }

    #[test]
    fn report_popup_expires_unless_the_player_takes_over() {
        let mut o = OverlayState::default();
        o.on_status(Status::InMenu);
        o.pop_up_report();
        o.expire_popup(Instant::now());
        assert_eq!(o.visibility, Visibility::ClickThrough);
        let later = Instant::now() + REPORT_POPUP;
        o.expire_popup(later);
        assert_eq!(o.visibility, Visibility::Hidden);

        o.pop_up_report();
        o.toggle_clickable(Status::InMenu);
        o.expire_popup(later + REPORT_POPUP);
        assert_eq!(o.visibility, Visibility::Clickable, "a report being used stays up");
    }

    #[test]
    fn layout_follows_resolution_aspect_ratio_and_display_scaling() {
        let first_card = [620.0 / 1920.0, 1040.0 / 1080.0];
        // Where a reference position ends up, in physical pixels.
        let px = |w: f32, h: f32, ppp: f32, layout| {
            let p = Canvas::new(Vec2::new(w, h), ppp).to_screen(first_card, layout) * ppp;
            (p.x.round(), p.y.round())
        };
        use Layout::{AgentSelect, Loading};
        assert_eq!(px(1920.0, 1080.0, 1.0, AgentSelect), (620.0, 1040.0));
        assert_eq!(px(1920.0, 1080.0, 1.5, AgentSelect), (620.0, 1040.0), "Windows scaling doesn't move the game's UI");
        assert_eq!(px(2560.0, 1440.0, 1.25, Loading), (827.0, 1387.0));
        // 21:9 centres the 16:9 layout: 440 px on each side.
        assert_eq!(px(3440.0, 1440.0, 1.0, AgentSelect), (1267.0, 1387.0));
        // 4:3 fits the width; agent select stays at the bottom, the loading screen is centred.
        assert_eq!(px(1280.0, 960.0, 1.0, AgentSelect), (413.0, 933.0));
        assert_eq!(px(1280.0, 960.0, 1.0, Loading), (413.0, 813.0));
    }

    #[test]
    fn boxes_keep_their_size_relative_to_the_game() {
        let width_px = |w: f32, h: f32, ppp: f32| AGENT_BOX.x * Canvas::new(Vec2::new(w, h), ppp).scale * ppp;
        assert_eq!(width_px(1920.0, 1080.0, 1.25).round(), 126.0, "cards are 136 px apart; 125% scaling must not overlap them");
        assert_eq!(width_px(3840.0, 2160.0, 1.5).round(), 252.0);
    }

    #[test]
    fn calibrated_positions_survive_the_round_trip() {
        let canvas = Canvas::new(Vec2::new(3440.0, 1440.0), 1.25);
        let anchor = canvas.to_anchor(canvas.to_screen([0.4, 0.7], Layout::Loading), Layout::Loading);
        assert!((anchor[0] - 0.4).abs() < 1e-4 && (anchor[1] - 0.7).abs() < 1e-4, "{anchor:?}");
        let off_screen = canvas.to_anchor(Pos2::new(-50.0, 0.0), Layout::Loading);
        assert_eq!(canvas.to_screen(off_screen, Layout::Loading).x.round(), 0.0);
    }

    #[test]
    fn local_player_moves_to_the_middle_card() {
        let slot = |p: &str, me: bool| Slot {
            puuid: p.into(),
            side: Side::Ally,
            agent: None,
            locked: false,
            hidden: false,
            is_self: me,
        };
        let mut slots = vec![slot("me", true), slot("a", false), slot("b", false), slot("c", false), slot("d", false)];
        move_self_to_middle(&mut slots);
        let order: Vec<&str> = slots.iter().map(|s| s.puuid.as_str()).collect();
        assert_eq!(order, ["a", "b", "me", "c", "d"]);
    }
}
