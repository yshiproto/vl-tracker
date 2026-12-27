#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod details;
mod henrik_api;
mod history;
mod impact;
mod match_cache;
mod model;
mod overlay;
mod party;
#[cfg(test)]
mod realcheck;
mod report;
mod riot_local;
mod val_assets;
mod win32;
mod worker;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::mpsc;

use eframe::egui::{self, Color32, RichText};
use tokio::sync::mpsc::UnboundedSender;

use crate::config::Config;
use crate::model::{
    Command, Depth, Event, Fetch, IconKey, Impact, MatchReport, Progress, RankProfile, Roster,
    Side, Slot, Stats, Status,
};
use crate::overlay::{EXCLUSIVE_NOTICE, OverlayState};
use crate::val_assets::Assets;
use crate::win32::Hotkey;

const ICON_SIZE: f32 = 28.0;
/// Riot requires this notice to be visible in third-party apps.
const LEGAL_NOTICE: &str = concat!(
    "vltracker ",
    env!("CARGO_PKG_VERSION"),
    " isn't endorsed by Riot Games and doesn't reflect the views or opinions of Riot Games or anyone \
     officially involved in producing or managing Riot Games properties. Riot Games, and all associated \
     properties are trademarks or registered trademarks of Riot Games, Inc."
);

fn main() -> eframe::Result {
    // reqwest is built without a bundled crypto provider; use ring for all TLS.
    let _ = rustls::crypto::ring::default_provider().install_default();

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("vltracker")
            .with_inner_size([1100.0, 560.0])
            .with_min_inner_size([760.0, 360.0]),
        ..Default::default()
    };
    let result = eframe::run_native(
        "vltracker",
        options,
        Box::new(|cc| Ok(Box::new(App::new(&cc.egui_ctx)))),
    );
    if let Err(e) = &result {
        win32::show_error(&format!(
            "vltracker could not open its window: {e}\n\nUpdating your graphics driver usually fixes this."
        ));
    }
    result
}

#[derive(Default)]
struct PlayerInfo {
    riot_id: Option<String>,
    rank: Fetch<RankProfile>,
    stats: Fetch<Stats>,
    impact: Fetch<Impact>,
    /// Deepest level `impact` covers so far.
    impact_depth: Depth,
    progress: Option<Progress>,
    progress_at: Option<std::time::Instant>,
    /// Who this player queued with recently, and in how many matches.
    mates: HashMap<String, u32>,
}

enum Lookup {
    Pending(String),
    Resolved(String),
    Failed { query: String, reason: String },
}

struct App {
    events: mpsc::Receiver<Event>,
    commands: UnboundedSender<Command>,
    config: Config,
    key_input: String,
    lookup_input: String,
    status: Status,
    /// From the worker.
    notice: Option<String>,
    /// From the UI itself (config save, dead worker).
    local_notice: Option<String>,
    assets: Option<Arc<Assets>>,
    /// The logged-in player.
    me: Option<String>,
    roster: Option<Roster>,
    players: HashMap<String, PlayerInfo>,
    /// Likely parties in the current lobby: puuid → party number.
    parties: HashMap<String, usize>,
    /// The local player's rank rating change per match ID.
    rr: HashMap<String, i32>,
    /// The last finished match.
    report: Option<Arc<MatchReport>>,
    lookup: Option<Lookup>,
    icons: HashMap<IconKey, egui::TextureHandle>,
    icons_requested: HashSet<IconKey>,
    hotkeys: mpsc::Receiver<Hotkey>,
    overlay: OverlayState,
    /// Player shown in the main window's details panel.
    details: Option<String>,
    /// Requested impact depth for everyone.
    depth: Depth,
    /// (remaining requests, seconds to reset, when reported).
    quota: Option<(u32, u32, std::time::Instant)>,
}

impl App {
    fn new(ctx: &egui::Context) -> Self {
        // The overlay's dark panels need light text, whatever theme Windows uses.
        ctx.set_theme(egui::Theme::Dark);
        let config = Config::load();
        let api_key = config.henrik_api_key.clone();
        let (events, commands) = worker::spawn(
            ctx.clone(),
            api_key.clone(),
            config.overlay.round_start_markers.clone(),
        );
        let (hotkey_tx, hotkeys) = mpsc::channel();
        let repaint = ctx.clone();
        let hotkey_error = win32::spawn_hotkeys(
            &config.overlay.hotkey,
            &config.overlay.calibrate_hotkey,
            move |key| {
                if hotkey_tx.send(key).is_ok() {
                    repaint.request_repaint();
                }
            },
        )
        .err();
        Self {
            events,
            commands,
            key_input: api_key,
            config,
            lookup_input: String::new(),
            status: Status::WaitingForClient,
            notice: None,
            local_notice: hotkey_error.map(|e| format!("Overlay hotkeys: {e}")),
            assets: None,
            me: None,
            roster: None,
            players: HashMap::new(),
            parties: HashMap::new(),
            rr: HashMap::new(),
            report: None,
            lookup: None,
            icons: HashMap::new(),
            icons_requested: HashSet::new(),
            hotkeys,
            overlay: OverlayState::default(),
            details: None,
            depth: Depth::Last10,
            quota: None,
        }
    }

    fn apply(&mut self, ctx: &egui::Context, event: Event) {
        match event {
            Event::Status(s) => {
                self.status = s;
                self.overlay.on_status(s);
            }
            Event::Assets(a) => self.assets = Some(a),
            Event::Roster(r) => {
                if self.details.as_deref().is_some_and(|puuid| {
                    !r.as_ref()
                        .is_some_and(|roster| roster.slots.iter().any(|s| s.puuid == puuid))
                        && self.me.as_deref() != Some(puuid)
                        && !matches!(&self.lookup, Some(Lookup::Resolved(found)) if found == puuid)
                }) {
                    self.details = None;
                }
                self.roster = r;
                self.update_parties();
            }
            Event::Name { puuid, riot_id } => {
                self.players.entry(puuid).or_default().riot_id = Some(riot_id)
            }
            Event::Rank { puuid, rank } => self.players.entry(puuid).or_default().rank = rank,
            Event::Stats { puuid, stats } => self.players.entry(puuid).or_default().stats = stats,
            Event::Impact {
                puuid,
                depth,
                impact,
            } => {
                let p = self.players.entry(puuid).or_default();
                p.impact = impact;
                p.impact_depth = depth;
            }
            Event::ImpactProgress { puuid, progress } => {
                let player = self.players.entry(puuid).or_default();
                player.progress = Some(progress);
                player.progress_at = Some(std::time::Instant::now());
            }
            Event::Quota {
                remaining,
                reset_secs,
            } => {
                self.quota = Some((remaining, reset_secs, std::time::Instant::now()));
            }
            Event::PartyMates { puuid, mates } => {
                // Arrives per page of history.
                self.players.entry(puuid).or_default().mates.extend(mates);
                self.update_parties();
            }
            Event::Me(puuid) => self.me = Some(puuid),
            Event::RrChanges(rr) => self.rr = rr,
            Event::Report(r) => {
                self.report = Some(r);
                if self.status == Status::InMenu && self.config.overlay.post_match_popup {
                    self.overlay.pop_up_report();
                }
            }
            Event::Icon { key, image } => {
                let tex = ctx.load_texture(format!("{key:?}"), image, egui::TextureOptions::LINEAR);
                self.icons.insert(key, tex);
            }
            Event::LookupResolved { query, puuid } => {
                if matches!(&self.lookup, Some(Lookup::Pending(q)) if *q == query) {
                    // A lookup is a request to inspect that player.
                    self.details = Some(puuid.clone());
                    self.lookup = Some(Lookup::Resolved(puuid));
                }
            }
            Event::LookupFailed { query, reason } => {
                if matches!(&self.lookup, Some(Lookup::Pending(q)) if *q == query) {
                    self.lookup = Some(Lookup::Failed { query, reason });
                }
            }
            Event::Notice(n) => self.notice = n,
        }
    }

    fn update_parties(&mut self) {
        let players = &self.players;
        let queued = |a: &str, b: &str| players.get(a).is_some_and(|p| p.mates.contains_key(b));
        self.parties = self
            .roster
            .as_ref()
            .map(|r| party::groups(r, queued))
            .unwrap_or_default();
    }

    fn send(&mut self, cmd: Command) {
        if self.commands.send(cmd).is_err() {
            self.local_notice = Some("Background worker stopped; restart the app.".into());
        }
    }

    /// Texture for an icon, requesting it from the worker on first use.
    fn icon(&mut self, key: IconKey) -> Option<egui::TextureId> {
        if let Some(tex) = self.icons.get(&key) {
            return Some(tex.id());
        }
        if self.icons_requested.insert(key.clone()) {
            self.send(Command::LoadIcon(key));
        }
        None
    }

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        let (label, color) = match self.status {
            Status::WaitingForClient => ("Waiting for Riot Client", Color32::GRAY),
            Status::InMenu => ("In Menu", Color32::from_rgb(120, 170, 255)),
            Status::AgentSelect => ("Agent Select", Color32::from_rgb(240, 200, 80)),
            Status::Loading => ("Loading Screen", Color32::from_rgb(240, 200, 80)),
            Status::LiveMatch => ("Live Match Detected", Color32::from_rgb(90, 210, 120)),
        };
        ui.horizontal_wrapped(|ui| {
            let (dot, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
            ui.painter().circle_filled(dot.center(), 5.0, color);
            ui.label(RichText::new(label).strong());
            if let Some((remaining, reset, at)) = self.quota {
                ui.separator();
                let remaining_time = reset.saturating_sub(at.elapsed().as_secs() as u32);
                let (text, color) = if remaining_time == 0 {
                    (
                        "API quota · awaiting next response".to_owned(),
                        Color32::from_gray(140),
                    )
                } else {
                    let color = if remaining < 10 {
                        Color32::from_rgb(230, 170, 90)
                    } else {
                        Color32::from_gray(140)
                    };
                    (
                        format!("API quota {remaining} left · resets in {remaining_time}s"),
                        color,
                    )
                };
                ui.label(RichText::new(text).small().color(color))
                    .on_hover_text(
                        "HenrikDev free tier: 30 requests/min, including its own calls to Riot",
                    );
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.horizontal(|ui| {
                ui.label("HenrikDev key");
                let key = ui.add(
                    egui::TextEdit::singleline(&mut self.key_input).password(true).hint_text("HDEV-…").desired_width(180.0),
                );
                let submitted = key.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                let changed = self.key_input.trim() != self.config.henrik_api_key;
                if (ui.add_enabled(changed, egui::Button::new("Save")).clicked() || submitted) && changed {
                    self.save_key();
                }
            });
            ui.horizontal(|ui| {
                ui.label("Lookup");
                let lookup = ui.add(
                    egui::TextEdit::singleline(&mut self.lookup_input).hint_text("Name#Tag").desired_width(170.0),
                );
                let submitted = lookup.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                let query = self.lookup_input.trim().to_owned();
                let pending = matches!(&self.lookup, Some(Lookup::Pending(q)) if q == &query);
                if (ui.add_enabled(!query.is_empty() && !pending, egui::Button::new("Search")).clicked() || submitted)
                    && !query.is_empty()
                    && !pending
                {
                    if matches!(&self.lookup, Some(Lookup::Resolved(old)) if self.details.as_ref() == Some(old)) {
                        self.details = None;
                    }
                    self.lookup = Some(Lookup::Pending(query.clone()));
                    self.send(Command::Lookup(query));
                }
            });
        });
        ui.horizontal_wrapped(|ui| {
            ui.label("Impact over");
            let mut depth = self.depth;
            egui::ComboBox::from_id_salt("depth")
                .selected_text(depth.selector_label())
                .show_ui(ui, |ui| {
                    for d in [Depth::Last10, Depth::Last20, Depth::Act] {
                        ui.selectable_value(&mut depth, d, d.selector_label());
                    }
                });
            if depth != self.depth {
                self.depth = depth;
                for player in self.players.values_mut() {
                    player.progress = Some(Progress::Fetching {
                        have: 0,
                        target: depth,
                    });
                    player.progress_at = Some(std::time::Instant::now());
                }
                self.send(Command::SetDepth(depth));
            }
            ui.separator();
            if ui
                .add_enabled(
                    self.overlay_has_content(),
                    egui::Button::new("Interact with overlay"),
                )
                .on_hover_text(format!(
                    "Toggle click-through with {}",
                    self.config.overlay.hotkey
                ))
                .clicked()
            {
                self.on_hotkey(Hotkey::Toggle);
            }
            let calibrating = self.overlay.is_calibrating();
            if ui
                .button(if calibrating {
                    "Save calibration"
                } else {
                    "Calibrate overlay"
                })
                .on_hover_text(format!(
                    "Drag boxes onto player cards · {}",
                    self.config.overlay.calibrate_hotkey
                ))
                .clicked()
            {
                self.on_hotkey(Hotkey::Calibrate);
            }
        });
        let exclusive = self
            .overlay
            .blocked_by_exclusive_fullscreen()
            .then_some(EXCLUSIVE_NOTICE);
        let notices = [
            self.local_notice.as_deref(),
            self.notice.as_deref(),
            exclusive,
        ];
        for notice in notices.into_iter().flatten() {
            let text = RichText::new(notice)
                .small()
                .color(Color32::from_rgb(230, 170, 90));
            ui.add(egui::Label::new(text).wrap());
        }
    }

    fn save_key(&mut self) {
        let key = self.key_input.trim().to_owned();
        let previous = std::mem::replace(&mut self.config.henrik_api_key, key.clone());
        if let Err(e) = self.config.save() {
            self.config.henrik_api_key = previous;
            self.local_notice = Some(format!("Could not save config: {e}"));
            return;
        }
        self.local_notice = None;
        self.send(Command::SetApiKey(key));
    }

    fn save_config(&mut self) {
        self.local_notice = match self.config.save() {
            Ok(()) => None,
            Err(e) => Some(format!("Could not save config: {e}")),
        };
    }

    fn lookup_panel(&mut self, ui: &mut egui::Ui) {
        let mut close = false;
        ui.horizontal(|ui| {
            ui.label(RichText::new("Lookup").strong());
            if ui.small_button("×").on_hover_text("Close").clicked() {
                close = true;
            }
        });
        match &self.lookup {
            Some(Lookup::Pending(q)) => {
                ui.label(RichText::new(format!("Searching {q}…")).weak());
            }
            Some(Lookup::Failed { query, reason }) => {
                ui.label(
                    RichText::new(format!("{query}: {reason}"))
                        .color(Color32::from_rgb(230, 120, 110)),
                );
            }
            Some(Lookup::Resolved(puuid)) => {
                let slot = Slot {
                    puuid: puuid.clone(),
                    side: Side::Ally,
                    agent: None,
                    locked: true,
                    hidden: false,
                    is_self: false,
                };
                egui::ScrollArea::horizontal()
                    .id_salt("lookup_scroll")
                    .show(ui, |ui| {
                        self.player_grid(ui, "lookup_grid", &[slot], Columns::Main);
                    });
            }
            None => {}
        }
        if close {
            if matches!(&self.lookup, Some(Lookup::Resolved(old)) if self.details.as_ref() == Some(old))
                && self.details.as_deref().is_some_and(|puuid| {
                    !self
                        .roster
                        .as_ref()
                        .is_some_and(|r| r.slots.iter().any(|s| s.puuid == puuid))
                })
            {
                self.details = None;
            }
            self.lookup = None;
        }
    }

    fn match_view(&mut self, ui: &mut egui::Ui) {
        let Some(roster) = &self.roster else {
            return self.menu_view(ui);
        };

        let mut slots = roster.slots.clone();
        slots.sort_by_key(|s| !s.is_self);
        let ffa = roster.ffa;
        let pregame = self.status == Status::AgentSelect;
        // Two ~480-point tables fit side by side at the default width; stack below that.
        let side_by_side = ui.available_width() >= 1000.0;
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| {
                if let Some(map) = self.current_map() {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(map).strong());
                        if let Some(line) = pregame.then(|| self.map_agents_line()).flatten() {
                            ui.label(RichText::new(line).weak());
                        }
                    });
                    ui.add_space(4.0);
                }
                if ffa {
                    ui.heading("Players");
                    egui::ScrollArea::horizontal()
                        .id_salt("ffa_scroll")
                        .show(ui, |ui| {
                            self.player_grid(ui, "ffa_grid", &slots, Columns::Main);
                        });
                    return;
                }
                let (allies, enemies): (Vec<Slot>, Vec<Slot>) =
                    slots.into_iter().partition(|s| s.side == Side::Ally);
                let team =
                    |app: &mut Self, ui: &mut egui::Ui, title: &str, id: &str, slots: &[Slot]| {
                        ui.heading(title);
                        if slots.is_empty() && pregame {
                            ui.label(
                                RichText::new("Enemies are revealed once the match loads.").weak(),
                            );
                        } else {
                            egui::ScrollArea::horizontal().id_salt(id).show(ui, |ui| {
                                app.player_grid(ui, id, slots, Columns::Main);
                            });
                        }
                    };
                if side_by_side {
                    ui.columns(2, |cols| {
                        team(self, &mut cols[0], "My Team", "ally_grid", &allies);
                        team(self, &mut cols[1], "Enemy Team", "enemy_grid", &enemies);
                    });
                } else {
                    team(self, ui, "My Team", "ally_grid", &allies);
                    ui.add_space(10.0);
                    team(self, ui, "Enemy Team", "enemy_grid", &enemies);
                }
            });
    }

    fn player_grid(&mut self, ui: &mut egui::Ui, id: &str, slots: &[Slot], columns: Columns) {
        self.grouped_grid(ui, id, &[("", slots)], columns, 1.0);
    }

    /// One grid so columns align across groups; a non-empty title adds a heading row before its group.
    /// `scale` multiplies sizes that don't come from the `Ui`'s style.
    fn grouped_grid(
        &mut self,
        ui: &mut egui::Ui,
        id: &str,
        groups: &[(&str, &[Slot])],
        columns: Columns,
        scale: f32,
    ) {
        let headers: &[&str] = match columns {
            Columns::Main => &["", "", "Riot ID", "Rank", "Impact", "K/D", "HS%"],
            Columns::Scoreboard => &["", "", "Riot ID", "Rank", "K/D", "HS%", "WR", "ACS", "ADR"],
        };
        egui::Grid::new(id)
            .striped(true)
            .num_columns(headers.len())
            .spacing([10.0 * scale, 4.0 * scale])
            .show(ui, |ui| {
                for (title, slots) in groups {
                    if !title.is_empty() {
                        // Title sits in the Riot ID column so the narrow icon columns keep their width.
                        ui.label("");
                        ui.label("");
                        ui.label(RichText::new(*title).heading());
                        ui.end_row();
                    }
                    for h in headers {
                        ui.label(RichText::new(*h).small().weak());
                    }
                    ui.end_row();
                    for slot in *slots {
                        self.player_row(ui, slot, columns, scale);
                        ui.end_row();
                    }
                }
            });
    }

    fn player_row(&mut self, ui: &mut egui::Ui, slot: &Slot, columns: Columns, scale: f32) {
        let agent_tex = slot
            .agent
            .clone()
            .and_then(|a| self.icon(IconKey::Agent(a)));
        let rank = self
            .players
            .get(&slot.puuid)
            .map(|p| p.rank.clone())
            .unwrap_or_default();
        let rank_tex = match &rank {
            Fetch::Ready(r) => self.icon(IconKey::Rank(r.current.tier)),
            _ => None,
        };

        // Hovered-but-not-locked agents render dimmed during agent select.
        let tint = if slot.locked {
            Color32::WHITE
        } else {
            Color32::from_white_alpha(90)
        };
        icon_cell(ui, agent_tex, tint, scale);
        icon_cell(ui, rank_tex, Color32::WHITE, scale);

        if slot.hidden {
            let agent = slot
                .agent
                .as_deref()
                .and_then(|a| self.assets.as_ref()?.agent_name(a));
            let text = match agent {
                Some(name) => format!("Hidden ({name})"),
                None => "Hidden".to_owned(),
            };
            ui.label(RichText::new(text).italics().weak())
                .on_hover_text("This player hid their name; their profile is not looked up.");
            let blanks = match columns {
                Columns::Main => 4,
                Columns::Scoreboard => 6,
            };
            for _ in 0..blanks {
                ui.label(RichText::new("—").weak());
            }
            return;
        }

        let info = self.players.get(&slot.puuid);
        let name = info.and_then(|p| p.riot_id.as_deref()).unwrap_or("…");
        let selected = self.details.as_deref() == Some(slot.puuid.as_str());
        let mut text = RichText::new(name);
        if slot.is_self {
            text = text.strong().color(Color32::from_rgb(240, 200, 80));
        }
        // Names in the main window open the details panel; the overlay scoreboard has no cursor.
        let mut toggle_details = false;
        let party = self.parties.get(&slot.puuid).copied();
        ui.horizontal(|ui| {
            party_dot(ui, party, scale);
            // The dot takes its room from the name, so the column keeps its width.
            let dot = if party.is_some() {
                8.0 * scale + ui.spacing().item_spacing.x
            } else {
                0.0
            };
            let size = [170.0 * scale - dot, 22.0 * scale];
            if columns == Columns::Main {
                if selected {
                    text = text.underline();
                }
                let label = egui::Label::new(text)
                    .truncate()
                    .sense(egui::Sense::click());
                toggle_details = ui
                    .add_sized(size, label)
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text(format!("Show details: {name}"))
                    .clicked();
            } else {
                ui.add_sized(size, egui::Label::new(text).truncate())
                    .on_hover_text(name);
            }
        });

        fetch_cell(ui, &rank, |_| self.rank_text(&rank));
        if columns == Columns::Main {
            let impact = info.map(|p| p.impact.clone()).unwrap_or_default();
            let depth = info.map(|p| p.impact_depth).unwrap_or_default();
            impact_cell(ui, &impact, depth);
        }
        let stats = info.map(|p| p.stats.clone()).unwrap_or_default();
        let hover = match &stats {
            Fetch::Ready(s) => Some(format!("Last {} competitive matches", s.matches)),
            _ => None,
        };
        let mut cells = vec![
            fetch_cell(ui, &stats, |s| format!("{:.2}", s.kd)),
            fetch_cell(ui, &stats, |s| format!("{:.0}%", s.hs_pct)),
        ];
        if columns == Columns::Scoreboard {
            cells.push(fetch_cell(ui, &stats, |s| {
                format!(
                    "{:.0}%",
                    s.wins as f32 * 100.0 / (s.wins + s.losses).max(1) as f32
                )
            }));
            cells.push(fetch_cell(ui, &stats, |s| format!("{:.0}", s.acs)));
            cells.push(fetch_cell(ui, &stats, |s| format!("{:.0}", s.adr)));
        }
        if let Some(h) = hover {
            for cell in cells {
                cell.on_hover_text(&h);
            }
        }
        if toggle_details {
            let selected = self.details.as_deref() == Some(slot.puuid.as_str());
            self.details = (!selected).then(|| slot.puuid.clone());
        }
    }
}

fn icon_cell(ui: &mut egui::Ui, tex: Option<egui::TextureId>, tint: Color32, scale: f32) {
    let size = egui::Vec2::splat(ICON_SIZE * scale);
    match tex {
        Some(id) => ui.add(egui::Image::new(egui::load::SizedTexture::new(id, size)).tint(tint)),
        None => ui.allocate_exact_size(size, egui::Sense::hover()).1,
    };
}

/// A dot in the party's colour before a name; nothing for players not known to be partied.
fn party_dot(ui: &mut egui::Ui, party: Option<usize>, scale: f32) {
    const COLORS: [Color32; 4] = [
        Color32::from_rgb(110, 180, 255),
        Color32::from_rgb(230, 130, 220),
        Color32::from_rgb(120, 220, 190),
        Color32::from_rgb(240, 160, 90),
    ];
    let Some(party) = party else { return };
    let (rect, response) =
        ui.allocate_exact_size(egui::Vec2::splat(8.0 * scale), egui::Sense::hover());
    ui.painter()
        .circle_filled(rect.center(), 3.5 * scale, COLORS[party % COLORS.len()]);
    response.on_hover_text(
        "Likely queued together: players with this colour shared a party in recent matches",
    );
}

/// Which stat columns a player grid shows.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Columns {
    /// Main window: includes the impact rating.
    Main,
    /// Overlay scoreboard: adds win rate, ACS and ADR.
    Scoreboard,
}

/// Label and colour for a 1.00-centred impact rating.
fn impact_label(rating: f32) -> (&'static str, Color32) {
    match rating {
        r if r >= 1.20 => ("Carry", Color32::from_rgb(90, 210, 120)),
        r if r >= 1.07 => ("Strong", Color32::from_rgb(150, 210, 110)),
        r if r > 0.93 => ("Neutral", Color32::from_gray(200)),
        r if r > 0.80 => ("Weak", Color32::from_rgb(230, 170, 90)),
        _ => ("Liability", Color32::from_rgb(230, 110, 100)),
    }
}

fn impact_cell(ui: &mut egui::Ui, impact: &Fetch<Impact>, depth: Depth) {
    let Fetch::Ready(i) = impact else {
        fetch_cell(ui, impact, |_| String::new());
        return;
    };
    let (label, color) = impact_label(i.rating);
    let suffix = match depth {
        Depth::Act if i.history_complete => format!("all {} act matches", i.matches),
        Depth::Act => format!("{}+ act matches", i.matches),
        _ => format!("last {} competitive matches", i.matches),
    };
    ui.label(
        RichText::new(format!("{:.2}", i.rating))
            .color(color)
            .strong(),
    )
    .on_hover_text(format!(
        "{label}: {:+.1}% round-win probability per round over {} rounds ({suffix})",
        i.wpa_per_round * 100.0,
        i.rounds
    ));
}

fn fetch_cell<T>(
    ui: &mut egui::Ui,
    value: &Fetch<T>,
    show: impl FnOnce(&T) -> String,
) -> egui::Response {
    match value {
        Fetch::Pending => ui.label(RichText::new("…").weak()),
        Fetch::Ready(v) => ui.label(show(v)),
        Fetch::Unavailable(reason) => ui.label(RichText::new("—").weak()).on_hover_text(reason),
    }
}

impl eframe::App for App {
    /// Runs before each frame and whenever the worker requests a repaint, even while minimized.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        while let Ok(event) = self.events.try_recv() {
            self.apply(ctx, event);
        }
        while let Ok(key) = self.hotkeys.try_recv() {
            self.on_hotkey(key);
        }
        self.overlay.expire_popup(std::time::Instant::now());
        self.open_overlay_while_minimized(ctx);
        if self
            .quota
            .is_some_and(|(_, reset, at)| at.elapsed().as_secs() < u64::from(reset))
            || self
                .players
                .values()
                .any(|p| matches!(p.progress, Some(Progress::RateLimited { .. })))
        {
            ctx.request_repaint_after(std::time::Duration::from_secs(1));
        }
    }

    /// Transparent so the overlay window shows the game through it; the main window paints
    /// opaque panels over the whole surface anyway.
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        egui::Panel::top("top_bar").show(ui, |ui| {
            ui.add_space(4.0);
            self.top_bar(ui);
            ui.add_space(2.0);
        });
        egui::Panel::bottom("legal").show(ui, |ui| {
            ui.add(egui::Label::new(RichText::new(LEGAL_NOTICE).small().weak()).wrap());
        });
        if self.lookup.is_some() {
            egui::Panel::bottom("lookup").show(ui, |ui| {
                ui.add_space(4.0);
                self.lookup_panel(ui);
                ui.add_space(4.0);
            });
        }
        if let Some(puuid) = self.details.clone() {
            egui::Panel::right("details")
                .resizable(false)
                .exact_size(details::CARD_WIDTH + 30.0)
                .show(ui, |ui| {
                    ui.add_space(4.0);
                    let mut close = false;
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Player details").strong());
                        if ui.small_button("×").on_hover_text("Close").clicked() {
                            close = true;
                        }
                    });
                    egui::ScrollArea::vertical()
                        .auto_shrink(false)
                        .show(ui, |ui| self.detail_card(ui, &puuid, 1.0));
                    if close {
                        self.details = None;
                    }
                });
        }
        egui::CentralPanel::default().show(ui, |ui| self.match_view(ui));
        self.show_overlay(ui.ctx());
    }
}

#[cfg(test)]
mod ui_tests {
    use super::*;

    fn app() -> App {
        let (_, events) = mpsc::channel();
        let (commands, _) = tokio::sync::mpsc::unbounded_channel();
        let (_, hotkeys) = mpsc::channel();
        App {
            events,
            commands,
            config: Config::default(),
            key_input: String::new(),
            lookup_input: String::new(),
            status: Status::AgentSelect,
            notice: None,
            local_notice: None,
            assets: None,
            me: None,
            roster: None,
            players: HashMap::new(),
            parties: HashMap::new(),
            rr: HashMap::new(),
            report: None,
            lookup: None,
            icons: HashMap::new(),
            icons_requested: HashSet::new(),
            hotkeys,
            overlay: OverlayState::default(),
            details: None,
            depth: Depth::Last10,
            quota: None,
        }
    }

    #[test]
    fn leaving_roster_closes_old_match_details_but_preserves_manual_lookup() {
        let ctx = egui::Context::default();
        let mut app = app();
        app.roster = Some(Roster {
            match_id: "old".into(),
            ffa: false,
            map: String::new(),
            slots: vec![Slot {
                puuid: "old-player".into(),
                side: Side::Ally,
                agent: None,
                locked: false,
                hidden: false,
                is_self: false,
            }],
        });
        app.details = Some("old-player".into());
        app.apply(&ctx, Event::Roster(None));
        assert!(app.details.is_none());

        app.lookup = Some(Lookup::Resolved("searched-player".into()));
        app.details = Some("searched-player".into());
        app.apply(&ctx, Event::Roster(None));
        assert_eq!(app.details.as_deref(), Some("searched-player"));
    }
}
