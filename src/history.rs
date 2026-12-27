//! Match history: the main window between matches, per-agent and per-map records, and the
//! post-match report card (shared with the overlay).

use std::collections::HashMap;

use eframe::egui::{self, Color32, RichText};

use crate::details::round_strip;
use crate::model::{Fetch, IconKey, MatchReport, MatchSummary, ReportPlayer, Side, Stats, Status};
use crate::{App, icon_cell, impact_label};

const GOOD: Color32 = Color32::from_rgb(90, 210, 120);
const BAD: Color32 = Color32::from_rgb(230, 110, 100);
const SELF: Color32 = Color32::from_rgb(240, 200, 80);
/// Matches listed in the history table.
const HISTORY_ROWS: usize = 25;

/// Results over a group of matches.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
struct Record {
    matches: u32,
    wins: u32,
    losses: u32,
    kills: u32,
    deaths: u32,
}

impl Record {
    fn add(&mut self, m: &MatchSummary) {
        self.matches += 1;
        self.wins += (m.rounds_won > m.rounds_lost) as u32;
        self.losses += (m.rounds_won < m.rounds_lost) as u32;
        self.kills += m.kills;
        self.deaths += m.deaths;
    }

    /// Percent of decided matches won.
    fn win_rate(self) -> f32 {
        self.wins as f32 * 100.0 / (self.wins + self.losses).max(1) as f32
    }

    fn kd(self) -> f32 {
        self.kills as f32 / self.deaths.max(1) as f32
    }
}

/// Matches grouped by `key`, most played first, then most won.
fn records<'a>(
    matches: impl IntoIterator<Item = &'a MatchSummary>,
    key: impl Fn(&'a MatchSummary) -> &'a str,
) -> Vec<(&'a str, Record)> {
    let mut groups: HashMap<&str, Record> = HashMap::new();
    for m in matches {
        groups.entry(key(m)).or_default().add(m);
    }
    let mut out: Vec<_> = groups.into_iter().collect();
    out.sort_by(|(ka, a), (kb, b)| b.matches.cmp(&a.matches).then(b.wins.cmp(&a.wins)).then(ka.cmp(kb)));
    out
}

/// One line per record: name, matches, win rate, K/D.
fn record_grid<'a>(ui: &mut egui::Ui, id: &str, rows: impl IntoIterator<Item = (&'a str, Record)>, scale: f32) {
    egui::Grid::new(id).num_columns(4).spacing([14.0 * scale, 3.0 * scale]).show(ui, |ui| {
        for (name, r) in rows {
            ui.label(RichText::new(name).color(Color32::from_gray(160)));
            ui.label(format!("{} played", r.matches));
            ui.label(RichText::new(format!("{:.0}% won", r.win_rate())).color(if r.wins >= r.losses { GOOD } else { BAD }));
            ui.label(RichText::new(format!("{:.2} K/D", r.kd())).weak());
            ui.end_row();
        }
    });
}

fn outcome(won: u32, lost: u32) -> (&'static str, Color32) {
    match won.cmp(&lost) {
        std::cmp::Ordering::Greater => ("Victory", GOOD),
        std::cmp::Ordering::Less => ("Defeat", BAD),
        std::cmp::Ordering::Equal => ("Draw", Color32::GRAY),
    }
}

/// First-run steps, shown until an API key is saved.
fn setup_help(ui: &mut egui::Ui) {
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.label(RichText::new("One-time setup").strong());
        ui.label("Ranks work right away. Match history, stats and impact need a free HenrikDev API key:");
        ui.horizontal_wrapped(|ui| {
            ui.label("1. Sign in and generate a Basic key at");
            ui.hyperlink_to("api.henrikdev.xyz", "https://api.henrikdev.xyz/dashboard/api-keys");
        });
        ui.label("2. Paste it into \"HenrikDev key\" above and press Save.");
        ui.label(
            RichText::new("The key is stored only on this PC. Don't share it or use someone else's.").small().weak(),
        );
    });
    ui.add_space(8.0);
}

fn rr_label(rr: i32) -> RichText {
    RichText::new(format!("{rr:+} RR")).color(if rr >= 0 { GOOD } else { BAD })
}

impl App {
    pub(crate) fn agent_name<'a>(&'a self, agent: &'a str) -> &'a str {
        self.assets.as_ref().and_then(|a| a.agent_name(agent)).unwrap_or("Unknown agent")
    }

    /// Display name of the current lobby's map.
    pub(crate) fn current_map(&self) -> Option<&str> {
        self.assets.as_ref()?.map_name(&self.roster.as_ref()?.map)
    }

    /// The main window while no match is on: last match report, history, and records.
    pub(crate) fn menu_view(&mut self, ui: &mut egui::Ui) {
        if self.config.henrik_api_key.is_empty() {
            setup_help(ui);
        }
        let Some(me) = self.me.clone() else {
            let msg = match self.status {
                Status::WaitingForClient => "Start the Riot Client and log in. Matches are detected automatically.",
                _ => "No active match. The lobby appears here when agent select starts.",
            };
            ui.centered_and_justified(|ui| ui.label(RichText::new(msg).weak()));
            return;
        };
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            self.profile_header(ui, &me);
            if self.report.is_some() {
                ui.add_space(6.0);
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    self.report_card(ui, "last_match", 1.0);
                    ui.add_space(4.0);
                    let popup = &mut self.config.overlay.post_match_popup;
                    if ui.checkbox(popup, "Show this over the game when a match ends").changed() {
                        self.save_config();
                    }
                });
            }
            ui.add_space(8.0);
            let stats = self.players.get(&me).map(|p| p.stats.clone()).unwrap_or_default();
            match &stats {
                Fetch::Ready(s) if ui.available_width() >= 820.0 => {
                    ui.columns(2, |cols| {
                        self.history_table(&mut cols[0], s);
                        self.records_view(&mut cols[1], s);
                    });
                }
                Fetch::Ready(s) => {
                    self.history_table(ui, s);
                    ui.add_space(8.0);
                    self.records_view(ui, s);
                }
                Fetch::Pending => {
                    ui.label(RichText::new("Loading match history…").weak());
                }
                Fetch::Unavailable(reason) => {
                    ui.label(RichText::new(format!("Match history unavailable: {reason}")).weak());
                }
            }
        });
    }

    fn profile_header(&mut self, ui: &mut egui::Ui, me: &str) {
        let info = self.players.get(me);
        let name = info.and_then(|p| p.riot_id.clone()).unwrap_or_else(|| "…".into());
        let rank = info.map(|p| p.rank.clone()).unwrap_or_default();
        let badge = match &rank {
            Fetch::Ready(r) => self.icon(IconKey::Rank(r.current.tier)),
            _ => None,
        };
        ui.horizontal(|ui| {
            icon_cell(ui, badge, Color32::WHITE, 1.0);
            let name = egui::Label::new(RichText::new(name).heading().color(SELF)).sense(egui::Sense::click());
            if ui.add(name).on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("Show details").clicked() {
                self.details = if self.details.as_deref() == Some(me) { None } else { Some(me.to_owned()) };
            }
            ui.label(self.rank_text(&rank));
        });
    }

    fn history_table(&mut self, ui: &mut egui::Ui, stats: &Stats) {
        ui.label(RichText::new("Competitive matches").strong());
        egui::Grid::new("history").striped(true).num_columns(8).spacing([12.0, 4.0]).show(ui, |ui| {
            for h in ["", "Map", "Score", "K / D / A", "ACS", "HS%", "RR", "Date"] {
                ui.label(RichText::new(h).small().weak());
            }
            ui.end_row();
            for m in stats.history.iter().take(HISTORY_ROWS) {
                let agent = self.icon(IconKey::Agent(m.agent.clone()));
                icon_cell(ui, agent, Color32::WHITE, 0.8);
                ui.label(&m.map);
                let (word, color) = outcome(m.rounds_won, m.rounds_lost);
                ui.label(RichText::new(format!("{}–{}", m.rounds_won, m.rounds_lost)).color(color)).on_hover_text(word);
                ui.label(format!("{} / {} / {}", m.kills, m.deaths, m.assists));
                ui.label(format!("{:.0}", m.acs));
                ui.label(format!("{:.0}%", m.hs_pct));
                match self.rr.get(&m.id) {
                    Some(rr) => ui.label(rr_label(*rr)),
                    None => ui.label(RichText::new("—").weak()),
                };
                ui.label(RichText::new(&m.date).weak());
                ui.end_row();
            }
        });
    }

    fn records_view(&self, ui: &mut egui::Ui, stats: &Stats) {
        ui.label(RichText::new(format!("Agents, last {} matches", stats.history.len())).strong());
        self.agent_records(ui, "agent_records", stats.history.iter(), 6, 1.0);
        ui.add_space(8.0);
        ui.label(RichText::new("Maps").strong());
        record_grid(ui, "map_records", records(stats.history.iter(), |m| &m.map), 1.0);
    }

    /// The local player's most-played agents on the current map, for agent select.
    pub(crate) fn map_agents_line(&self) -> Option<String> {
        let map = self.current_map()?;
        let Fetch::Ready(stats) = &self.players.get(self.me.as_ref()?)?.stats else { return None };
        let agents = records(stats.history.iter().filter(|m| m.map == map), |m| &m.agent);
        let line = |(agent, r): &(&str, Record)| {
            format!("{} {:.0}% of {}, {:.2} K/D", self.agent_name(agent), r.win_rate(), r.matches, r.kd())
        };
        (!agents.is_empty()).then(|| {
            format!("Your agents here: {}", agents.iter().take(3).map(line).collect::<Vec<_>>().join("  ·  "))
        })
    }

    /// The `limit` most-played agents in `matches`.
    pub(crate) fn agent_records<'a>(
        &'a self,
        ui: &mut egui::Ui,
        id: &str,
        matches: impl IntoIterator<Item = &'a MatchSummary>,
        limit: usize,
        scale: f32,
    ) {
        let rows = records(matches, |m| &m.agent).into_iter().take(limit).map(|(a, r)| (self.agent_name(a), r));
        record_grid(ui, id, rows, scale);
    }

    /// The last match: result, the local player against their average, and both teams.
    pub(crate) fn report_card(&mut self, ui: &mut egui::Ui, id: &str, scale: f32) {
        let Some(report) = self.report.clone() else { return };
        let (word, color) = outcome(report.rounds_won, report.rounds_lost);
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!("{word} {}–{}", report.rounds_won, report.rounds_lost)).heading().color(color),
            );
            ui.label(RichText::new(format!("{} · {}", report.map, report.queue)).weak());
            if let Some(rr) = self.rr.get(&report.match_id) {
                ui.label(rr_label(*rr).strong());
            }
        });
        self.benchmark(ui, &report);
        if let Some(i) = report.impact.as_ref().filter(|i| !i.recent_rounds.is_empty()) {
            ui.add_space(4.0 * scale);
            round_strip(ui, &i.recent_rounds, scale);
        }
        ui.add_space(4.0 * scale);
        egui::Grid::new(id).num_columns(7).spacing([12.0 * scale, 3.0 * scale]).show(ui, |ui| {
            for h in ["", "", "K / D / A", "ACS", "ADR", "HS%", "Impact"] {
                ui.label(RichText::new(h).small().weak());
            }
            ui.end_row();
            for (i, p) in report.players.iter().enumerate() {
                if i > 0 && p.side == Side::Enemy && report.players[i - 1].side == Side::Ally {
                    ui.label("");
                    ui.label(RichText::new("Enemy team").small().weak());
                    ui.end_row();
                }
                self.report_row(ui, p, scale);
                ui.end_row();
            }
        });
    }

    fn report_row(&mut self, ui: &mut egui::Ui, p: &ReportPlayer, scale: f32) {
        let agent = p.agent.clone().and_then(|a| self.icon(IconKey::Agent(a)));
        icon_cell(ui, agent, Color32::WHITE, 0.75 * scale);
        match &p.name {
            Some(name) if p.is_self => ui.label(RichText::new(name).strong().color(SELF)),
            Some(name) => ui.label(name),
            None => ui.label(RichText::new("Hidden").italics().weak()),
        };
        ui.label(format!("{} / {} / {}", p.kills, p.deaths, p.assists));
        ui.label(format!("{:.0}", p.acs));
        ui.label(format!("{:.0}", p.adr));
        ui.label(format!("{:.0}%", p.hs_pct));
        match p.impact {
            Some(rating) => ui.label(RichText::new(format!("{rating:.2}")).strong().color(impact_label(rating).1)),
            None => ui.label(RichText::new("—").weak()),
        };
    }

    /// The local player's numbers next to their recent average, coloured by which is better.
    fn benchmark(&self, ui: &mut egui::Ui, report: &MatchReport) {
        let Some(me) = report.players.iter().find(|p| p.is_self) else { return };
        let Some(Fetch::Ready(avg)) = self.me.as_ref().and_then(|m| self.players.get(m)).map(|p| &p.stats) else { return };
        let kd = me.kills as f32 / me.deaths.max(1) as f32;
        ui.horizontal(|ui| {
            for (label, now, usual, decimals) in [
                ("ACS", me.acs, avg.acs, 0),
                ("K/D", kd, avg.kd, 2),
                ("ADR", me.adr, avg.adr, 0),
                ("HS%", me.hs_pct, avg.hs_pct, 0),
            ] {
                ui.label(RichText::new(label).weak());
                ui.label(RichText::new(format!("{now:.decimals$}")).strong().color(if now >= usual { GOOD } else { BAD }));
                ui.label(RichText::new(format!("usually {usual:.decimals$}")).small().weak());
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_group_and_rank_by_matches_played() {
        let m = |agent: &str, won: u32, lost: u32, kills: u32| MatchSummary {
            id: String::new(),
            map: "Ascent".into(),
            agent: agent.into(),
            date: String::new(),
            rounds_won: won,
            rounds_lost: lost,
            kills,
            deaths: 10,
            assists: 0,
            acs: 0.0,
            hs_pct: 0.0,
        };
        let matches = [m("jett", 13, 5, 20), m("sova", 13, 9, 10), m("jett", 7, 13, 10), m("jett", 12, 12, 15)];
        let r = records(&matches, |m| &m.agent);
        assert_eq!(r.iter().map(|(a, _)| *a).collect::<Vec<_>>(), ["jett", "sova"]);
        let jett = r[0].1;
        assert_eq!((jett.matches, jett.win_rate(), jett.kd()), (3, 50.0, 1.5), "a draw is neither won nor lost");
    }
}
