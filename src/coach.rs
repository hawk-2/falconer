//! What each player should work on, and what went well, with the moments that show it.
//!
//! A tip compares a player with the other players in the same match. One match is too little to
//! grade anyone, so a tip says what happened and points at it; there is no overall score. The
//! cut-offs are open in `docs/math-review.md`.

use crate::{
    habits::{self, ALONE_M, MOVING_MPS},
    insights::{Inputs, FELT_MS},
    lurk,
    model::{list, pid, round, Id},
    play::{Outcome, Phase, Play, Role},
    story::{duel_id, parse_pid, team, Kind, Moment, Story, TRADE_MS},
};
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// Tips weaker than this aren't worth showing.
const WORTH_SAYING: f64 = 0.25;
/// Shooting on the move is only a problem for a player who hits this much less while doing it.
const MOVING_COSTS: f64 = 0.8;
/// A gap from the others has to be this many standard errors wide, or it could be luck.
const CLEAR: f64 = 1.5;
/// A share of fewer cases than this says little.
const FEW: usize = 10;
/// A thing to work on needs this many moments to watch.
const LEAST_REFS: usize = 3;
/// Too far away to help a teammate in a fight, in metres.
const TOO_FAR_M: f64 = 30.0;
/// A teammate this close to a fight is in it, in metres.
const IN_FIGHT_M: f64 = 20.0;
/// What a player away from the team achieves this soon after a fight still came of being away.
const PAID_MS: i64 = 5000;
/// Coming back to the team can end a lurk this long before a fight it was for.
const BACK_MS: i64 = 3000;
/// A gunfight from this far away is long range, in metres.
const LONG_M: f64 = 25.0;
/// Guns made for one shot from far away, and how far away that is.
const SNIPERS: [&str; 4] = ["Operator", "Outlaw", "Marshal", "Tour de Force"];
const SNIPED_M: f64 = 15.0;
/// Guides say to aim these at the body (docs/guns.md).
const AIMED_AT_BODY: [&str; 4] = ["Operator", "Bucky", "Judge", "Shorty"];
/// A team fight over sooner than this is too quick for a lurker to help with.
const QUICK_MS: i64 = 4000;
/// Fewer lurks than this say little about a player's lurking.
const FEW_LURKS: usize = 3;
/// An ability used this long before a fight ended was part of it.
const HELPED_MS: i64 = 6000;
/// Half of the game's horizontal view, in degrees. An enemy further round came from off screen, so
/// where the crosshair was says nothing about aim.
const ON_SCREEN_DEG: f64 = 51.5;
/// Someone who dies this soon after a teammate had no time to answer.
const ANSWER_MS: i64 = 1000;
/// The killer has to be in view this long to be shot at, looked at this often.
const IN_VIEW_MS: i64 = 250;
const LOOK_MS: i64 = 125;
const MOST_FIXES: usize = 3;
const MOST_STRENGTHS: usize = 3;
const MOST_REFS: usize = 5;

/// A moment that shows a tip.
#[derive(Clone)]
struct Ref {
    round: Option<i64>,
    t: i64,
    duel: Option<String>,
}

impl Ref {
    fn moment(story: &Story, moment: &Moment) -> Self {
        Self {
            round: Some(story.number),
            t: moment.t,
            duel: duel_id(moment.duel),
        }
    }
    /// A row of `insights.json` that carries `round` and `duel_id`.
    fn row(row: &Value, time: &str) -> Option<Self> {
        Some(Self {
            round: row["round"].as_i64(),
            t: row[time].as_i64()?,
            duel: row["duel_id"].as_str().map(str::to_owned),
        })
    }
}

struct Tip {
    kind: &'static str,
    fix: bool,
    severity: f64,
    title: String,
    detail: String,
    value: f64,
    lobby: Option<f64>,
    unit: &'static str,
    count: Option<usize>,
    of: Option<usize>,
    opponent: Option<Id>,
    refs: Vec<Ref>,
}

/// One number for one player, with how much it rests on.
#[derive(Clone, Default)]
struct Reading {
    value: f64,
    count: Option<usize>,
    of: usize,
    /// What the detail line needs besides the number.
    note: String,
    /// Moments that show the problem.
    refs: Vec<Ref>,
    /// Moments that show it going well.
    good: Vec<Ref>,
    /// What a median is of. Empty for a share.
    values: Vec<f64>,
    /// Counts for the lobby's average, but isn't a problem for this player.
    harmless: bool,
}

impl Reading {
    fn share(count: usize, of: usize, refs: Vec<Ref>) -> Option<Self> {
        (of > 0).then(|| Self {
            value: count as f64 / of as f64,
            count: Some(count),
            of,
            refs,
            ..Self::default()
        })
    }
}

/// How to turn a number into a tip and a measure.
struct Rule {
    /// Tip kind and title when the number is worse than the lobby's, and when it's better.
    fix: Option<(&'static str, &'static str)>,
    strength: Option<(&'static str, &'static str)>,
    /// Section and kind of the row in `measures`.
    measure: Option<(&'static str, &'static str)>,
    /// Whether one match is enough to call the number good or bad.
    judged: bool,
    higher_is_worse: bool,
    /// The gap from the lobby's average that makes a tip as strong as it gets.
    scale: f64,
    /// With less than this to go on, the tip gets weaker in proportion.
    enough: usize,
    /// With less than this there is no tip, and the measure is called thin.
    least: usize,
    unit: &'static str,
    detail: fn(&Reading, f64) -> String,
}

/// What the comparisons found.
#[derive(Default)]
struct Board {
    tips: BTreeMap<Id, Vec<Tip>>,
    measures: Vec<Value>,
}

fn percent(value: f64) -> String {
    // Halves go up, as they do in the viewer. `{:.0}` would round them to even.
    format!("{}%", (value * 100.0).round())
}

/// How far a share of `n` cases strays from `rate` by luck. `rate` came from `of` cases of its
/// own, so it is pulled towards a half: nobody doing something in ten cases isn't never.
fn share_error(rate: f64, of: usize, n: usize) -> f64 {
    let rate = (rate * of as f64 + 1.0) / (of as f64 + 2.0);
    (rate * (1.0 - rate) / n as f64).sqrt()
}

/// How far the median of `n` cases strays by luck, when single cases spread as `values` do.
fn median_error(values: &[f64], n: usize) -> f64 {
    let middle = habits::median(values.to_vec()).unwrap_or_default();
    let away = values.iter().map(|v| (v - middle).abs()).collect();
    let mut spread = 1.4826 * habits::median(away).unwrap_or_default();
    if spread == 0.0 {
        // More than half of the cases are the same.
        spread = deviation(values);
    }
    1.2533 * spread / (n as f64).sqrt()
}

/// The standard deviation.
fn deviation(values: &[f64]) -> f64 {
    let count = values.len().max(1) as f64;
    let mean = values.iter().sum::<f64>() / count;
    (values.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / count).sqrt()
}

/// Compare every player's reading with the average of the others that `with` picks.
fn compare(
    rule: &Rule,
    readings: &BTreeMap<Id, Reading>,
    with: impl Fn(Id, Id) -> bool,
    board: &mut Board,
) {
    for (&id, mine) in readings {
        let others: Vec<_> = readings
            .iter()
            .filter(|(&o, _)| o != id && with(id, o))
            .map(|(_, r)| r)
            .collect();
        // Weighted, so someone with two shots doesn't count as much as someone with two hundred.
        let weight: usize = others.iter().map(|r| r.of).sum();
        let sum = others.iter().map(|r| r.value * r.of as f64).sum::<f64>();
        let lobby = (weight > 0).then(|| sum / weight as f64);
        let gap =
            lobby.map_or(0.0, |l| mine.value - l) * if rule.higher_is_worse { 1.0 } else { -1.0 };
        let error = if mine.values.is_empty() {
            share_error(lobby.unwrap_or_default(), weight, mine.of)
        } else {
            let all: Vec<_> = others.iter().flat_map(|r| r.values.clone()).collect();
            median_error(&all, mine.of)
        };
        let thin = lobby.is_none() || mine.of < rule.least;
        let clear = !thin && gap != 0.0 && gap.abs() >= CLEAR * error;
        // One or two cases can look like a lot next to a lobby where nobody did it.
        let rare = rule.higher_is_worse && mine.count.is_some_and(|count| count < LEAST_REFS);
        let harmless = gap > 0.0 && (mine.harmless || rare);
        if let Some((section, kind)) = rule.measure {
            let verdict = match (thin, clear && rule.judged && !harmless) {
                (true, _) => "thin",
                (_, false) => "even",
                _ if gap > 0.0 => "worse",
                _ => "better",
            };
            board.measures.push(json!({
                "player_id": pid(id), "section": section, "kind": kind,
                "value": round(mine.value, 5), "lobby": lobby.map(|v| round(v, 5)),
                "unit": rule.unit, "count": mine.count, "of": mine.of, "verdict": verdict,
                "refs": moments(&mine.refs),
            }));
        }
        let Some((kind, title)) = (if gap > 0.0 { rule.fix } else { rule.strength }) else {
            continue;
        };
        let Some(lobby) = lobby.filter(|_| clear && !harmless) else {
            continue;
        };
        let sure = (mine.of as f64 / rule.enough as f64).min(1.0);
        board.tips.entry(id).or_default().push(Tip {
            kind,
            fix: gap > 0.0,
            severity: (gap.abs() / rule.scale).min(1.0) * sure,
            title: title.to_owned(),
            detail: (rule.detail)(mine, lobby),
            value: mine.value,
            lobby: Some(lobby),
            unit: rule.unit,
            count: mine.count,
            of: mine.count.map(|_| mine.of),
            opponent: None,
            refs: if gap > 0.0 { &mine.refs } else { &mine.good }.clone(),
        });
    }
}

fn moments(refs: &[Ref]) -> Vec<Value> {
    refs.iter()
        .take(MOST_REFS)
        .map(|r| json!({"round": r.round, "t_ms": r.t, "duel_id": r.duel}))
        .collect()
}

/// A lurk, as `findings.json` tells it.
struct Lurk {
    player: Id,
    round: Option<i64>,
    from: i64,
    to: i64,
    killed: bool,
    impact: bool,
    /// Teammates came to where the player had been holding, so it wasn't a try of their own.
    joined: bool,
    /// The team's hit was over this soon after its first death, if there was one.
    fight_ms: Option<i64>,
    /// The fight that ended it, if it cost the player their life.
    ended: Option<Ref>,
}

impl Lurk {
    fn read(row: &Value) -> Option<Self> {
        let kind = row["kind"].as_str().filter(|k| k.starts_with("lurk"))?;
        let number = |name: &str| row["numbers"][name].as_f64();
        let from = number("lurk_from_ms")? as i64;
        let lost = matches!(kind, "lurk_caught" | "lurk_heard");
        Some(Self {
            player: parse_pid(row["player_id"].as_str()?)?,
            round: row["round"].as_i64(),
            from,
            to: from + number("lurk_ms")? as i64,
            killed: kind == "lurk_worked",
            impact: number("impact") > Some(0.0),
            joined: number("team_joined") > Some(0.0),
            fight_ms: number("team_fight_ms").map(|ms| ms as i64),
            ended: Ref::row(row, "t_ms").filter(|_| lost),
        })
    }
}

struct Context<'a> {
    input: &'a Inputs<'a>,
    insights: &'a Value,
    lurks: Vec<Lurk>,
    plays: &'a [Play],
    stories: &'a [Story],
}

impl<'a> Context<'a> {
    fn ids(&self) -> impl Iterator<Item = Id> + 'a {
        let stories = self.stories;
        let input = self.input;
        let played = move |id: &Id| stories.iter().any(|s| s.present.contains(id));
        input.players.by_id.keys().copied().filter(played)
    }

    fn readings(&self, read: impl Fn(Id) -> Option<Reading>) -> BTreeMap<Id, Reading> {
        self.ids().filter_map(|id| Some((id, read(id)?))).collect()
    }

    fn kills(&self, id: Id) -> impl Iterator<Item = (&'a Story, &'a Moment)> {
        let stories = self.stories;
        stories.iter().flat_map(move |s| {
            let moments = s.moments.iter();
            // Shooting someone who left their character standing there is no fight.
            let there = |m: &&Moment| m.victim.is_some_and(|v| s.present.contains(&v));
            moments
                .filter(move |m| m.kind == Kind::Kill && m.player == Some(id) && there(m))
                .map(move |m| (s, m))
        })
    }

    /// The attackers' hit that a moment is part of.
    fn hit(&self, story: &Story, t: i64) -> Option<&'a Phase> {
        let play = self.plays.iter().find(|p| p.round == story.number);
        play?.hit(t)
    }

    /// Whether a player who died first was going in first for a hit that got something for it: a
    /// trade or the site.
    fn paid_entry(&self, story: &Story, id: Id, death: &Moment) -> bool {
        let hit = self.hit(story, death.t);
        let hit = hit.filter(|hit| hit.role(id) == Some(Role::Entry));
        hit.is_some_and(|hit| {
            death.traded || matches!(hit.outcome, Some(Outcome::Planted | Outcome::Won))
        })
    }

    /// Whether a player was lurking. Being alone was the plan then.
    fn lurking(&self, id: Id, t: i64) -> bool {
        let mut mine = self.lurks.iter().filter(|l| l.player == id);
        mine.any(|l| (l.from..=l.to + BACK_MS).contains(&t))
    }

    fn deaths(&self, id: Id) -> Vec<(&'a Story, &'a Moment)> {
        habits::deaths(self.stories, id).collect()
    }

    /// Rows of one of `insights.json`'s lists that belong to a player.
    fn rows(&self, name: &str, id: Id) -> impl Iterator<Item = &'a Value> {
        let id = pid(id);
        list(&self.insights[name])
            .iter()
            .filter(move |row| row["player_id"] == id.as_str())
    }

    fn untraded(&self, id: Id) -> Option<Reading> {
        let mut deaths = self.deaths(id);
        deaths.retain(|(_, m)| !self.lurking(id, m.t));
        let alone: Vec<_> = deaths.iter().filter(|(_, m)| !m.traded).collect();
        // Being the last one alive isn't a trading problem.
        let mine = |s: &Story, m: &Moment| {
            m.alive.get(team(self.input, id)).copied().unwrap_or(0) > 0 && m.t <= s.end
        };
        let refs = alone
            .iter()
            .filter(|(s, m)| mine(s, m))
            .map(|(s, m)| Ref::moment(s, m));
        let with_team = deaths.iter().filter(|(s, m)| mine(s, m)).count();
        let refs: Vec<_> = refs.collect();
        Reading::share(refs.len(), with_team, refs)
    }

    fn isolated(&self, id: Id) -> Option<Reading> {
        let mut far = Vec::new();
        let mut of = 0;
        for (s, m) in self.deaths(id) {
            if self.lurking(id, m.t) {
                continue;
            }
            if let Some(distance) = habits::nearest_teammate(self.input, s, id, m.t) {
                of += 1;
                if distance > ALONE_M {
                    far.push((distance, Ref::moment(s, m)));
                }
            }
        }
        far.sort_by(|a, b| b.0.total_cmp(&a.0));
        let refs: Vec<_> = far.into_iter().map(|(_, r)| r).collect();
        Reading::share(refs.len(), of, refs)
    }

    fn firsts(&self, id: Id, died: bool) -> Option<Reading> {
        // Someone who died first on a lurk wasn't their team's entry.
        let lurked = |s: &Story| {
            let death = s.first_kill().filter(|m| died && m.victim == Some(id));
            death.is_some_and(|m| self.lurking(id, m.t))
        };
        let rounds = self
            .stories
            .iter()
            .filter(|s| s.present.contains(&id) && !lurked(s));
        let refs: Vec<_> = rounds
            .clone()
            .filter_map(|s| Some((s, s.first_kill()?)))
            .filter(|(_, m)| Some(id) == if died { m.victim } else { m.player })
            .filter(|(s, m)| !died || !self.paid_entry(s, id, m))
            .map(|(s, m)| Ref::moment(s, m))
            .collect();
        let mut reading = Reading::share(refs.len(), rounds.count(), refs)?;
        reading.good.clone_from(&reading.refs);
        Some(reading)
    }

    /// Deaths while the player's team had more players alive.
    fn leads_lost(&self, id: Id) -> Option<Reading> {
        let deaths = self.deaths(id);
        let refs: Vec<_> = deaths
            .iter()
            .filter(|(s, m)| habits::was_ahead(self.input, s, id, m.t))
            .map(|(s, m)| Ref::moment(s, m))
            .collect();
        Reading::share(refs.len(), deaths.len(), refs)
    }

    fn moving(&self, id: Id) -> Option<Reading> {
        let mut steps = habits::steps(self.input, id);
        steps.retain(|s| s.opening);
        let moving: Vec<_> = steps.iter().filter(|s| s.speed > MOVING_MPS).collect();
        // Lost fights with the most shots fired on the move.
        let mut lost: Vec<_> = self
            .deaths(id)
            .into_iter()
            .filter_map(|(s, m)| {
                let duel = &self.input.duels[m.duel?];
                let during = moving
                    .iter()
                    .filter(|x| duel.start() <= x.t && x.t <= duel.end());
                Some((during.count(), Ref::moment(s, m)))
            })
            .filter(|(count, _)| *count > 0)
            .collect();
        lost.sort_by_key(|(count, _)| std::cmp::Reverse(*count));
        let refs = lost.into_iter().map(|(_, r)| r).collect();
        let mut reading = Reading::share(moving.len(), steps.len(), refs)?;
        let still = steps.len() - moving.len();
        let hits = |moving: bool| {
            steps
                .iter()
                .filter(|s| s.hit && (s.speed > MOVING_MPS) == moving)
                .count()
        };
        if !moving.is_empty() && still > 0 {
            let running = hits(true) as f64 / moving.len() as f64;
            let still = hits(false) as f64 / still as f64;
            reading.note = format!("hit {} moving, {} still", percent(running), percent(still));
            reading.harmless = running > still * MOVING_COSTS;
        }
        Some(reading)
    }

    fn headshots(&self, id: Id) -> Option<Reading> {
        let (mut head, mut all) = (0, 0);
        // Nobody aims these at the head, so they'd make a sniper look bad.
        let aimed = |row: &&Value| !AIMED_AT_BODY.iter().any(|gun| row["weapon"] == *gun);
        for row in self.rows("weapons", id).filter(aimed) {
            let hits = |key: &str| row[key].as_u64().unwrap_or(0) as usize;
            head += hits("head_hits");
            all += hits("head_hits") + hits("body_hits") + hits("leg_hits");
        }
        // First shots that landed furthest below the head, in fights this player lost.
        let lost: Vec<_> = self
            .deaths(id)
            .iter()
            .filter_map(|(_, m)| duel_id(m.duel))
            .collect();
        let mut low: Vec<_> = self
            .rows("shots", id)
            .filter(|s| s["n"] == 1 && lost.iter().any(|d| s["duel_id"] == d.as_str()))
            .filter_map(|s| Some((s["error_pitch_deg"].as_f64()?, Ref::row(s, "t_ms")?)))
            .filter(|(error, _)| *error > 0.0)
            .collect();
        low.sort_by(|a, b| b.0.total_cmp(&a.0));
        let mut reading = Reading::share(head, all, low.into_iter().map(|(_, r)| r).collect())?;
        reading.good = self
            .kills(id)
            .filter(|(_, m)| m.headshot == true)
            .map(|(s, m)| Ref::moment(s, m))
            .collect();
        Some(reading)
    }

    fn trade_kills(&self, id: Id) -> Option<Reading> {
        let good: Vec<_> = self
            .kills(id)
            .filter(|(_, m)| m.trades.is_some())
            .map(|(s, m)| Ref::moment(s, m))
            .collect();
        let rounds = self.stories.iter().filter(|s| s.present.contains(&id));
        let mut reading = Reading::share(good.len(), rounds.count(), Vec::new())?;
        reading.good = good;
        Some(reading)
    }

    /// Whether a player near a teammate's death had the time and, where walls are known, a line of
    /// sight to answer it.
    fn could_answer(&self, story: &Story, death: &Moment, id: Id) -> bool {
        if death.tried.contains(&id) {
            return true;
        }
        let dies = |who: Id| {
            let mut later = story.moments.iter().filter(|m| m.t >= death.t);
            later
                .find(|m| m.is_death() && m.victim == Some(who))
                .map_or(i64::MAX, |m| m.t)
        };
        let gone = dies(id);
        if gone < death.t + ANSWER_MS {
            return false;
        }
        let (Some(walls), Some(killer)) = (self.input.walls, death.player) else {
            return true;
        };
        let tracks = |id: Id| self.input.tracks.get(&id);
        let (Some(mine), Some(theirs)) = (tracks(id), tracks(killer)) else {
            return true;
        };
        let head = |track, t| self.input.stances.head(track, t);
        let until = (death.t + TRADE_MS)
            .min(story.end)
            .min(gone)
            .min(dies(killer));
        let seen = (death.t..=until)
            .step_by(LOOK_MS as usize)
            .filter(|&t| walls.clear(head(mine, t), head(theirs, t)))
            .count();
        seen as i64 * LOOK_MS >= IN_VIEW_MS
    }

    /// Teammates who died close by and whose killer this player never shot at.
    fn missed_trades(&self, id: Id) -> Option<Reading> {
        let chances: Vec<_> = self
            .stories
            .iter()
            .flat_map(|s| s.moments.iter().map(move |m| (s, m)))
            .filter(|(s, m)| m.near.contains(&id) && m.t <= s.end && self.could_answer(s, m, id))
            .collect();
        let refs: Vec<_> = chances
            .iter()
            .filter(|(_, m)| !m.traded && !m.tried.contains(&id))
            .map(|(s, m)| Ref::moment(s, m))
            .collect();
        Reading::share(refs.len(), chances.len(), refs)
    }

    /// Whether a player who was alone at `t` did nothing useful with it: no kill, no damage and no
    /// enemy kept from the team.
    fn idle(&self, story: &Story, id: Id, t: i64) -> bool {
        let since = habits::alone_since(self.input, story, id, t);
        let until = habits::alone_until(self.input, story, id, t) + PAID_MS;
        let impact = lurk::impact(self.input, story, id, since, until.min(story.end));
        impact.kills == 0 && impact.damage == 0.0 && impact.pulled.is_empty()
    }

    /// Teammates killed on attack in a fight the team took together, while this player was alone,
    /// far away and doing nothing else for the team.
    fn far_on_attack(&self, id: Id) -> Option<Reading> {
        let mine = team(self.input, id);
        let attacks = self
            .stories
            .iter()
            .filter(|s| s.sides.get(mine).is_some_and(|side| side == "attack"));
        let (mut of, mut far) = (0, Vec::new());
        for story in attacks {
            let mut away = Vec::new();
            // Attackers spread out to hold a planted spike.
            let before = story.moments.iter().take_while(|m| m.kind != Kind::Plant);
            for m in before.filter(|m| m.kind == Kind::Kill) {
                let Some(mate) = m.victim.filter(|&v| v != id && team(self.input, v) == mine)
                else {
                    continue;
                };
                let alive = habits::alive_before(story, m.t);
                if m.t > story.end || !alive.contains(&id) {
                    continue;
                }
                // Where the round's play is known, only a hit is a fight to be late for.
                let known = self.input.walls.is_some() && !self.plays.is_empty();
                let role = match self.hit(story, m.t) {
                    _ if !known => None,
                    Some(hit) => hit.role(id),
                    None => continue,
                };
                let apart = |a: Id, b: Id| habits::apart(self.input, a, b, m.t);
                // A teammate who went off alone can't be helped by staying with the team.
                let mut others = alive
                    .iter()
                    .filter(|&&o| o != id && o != mate && team(self.input, o) == mine);
                let together = others.any(|&o| apart(o, mate).is_some_and(|d| d <= IN_FIGHT_M));
                let Some(distance) = apart(id, mate) else {
                    continue;
                };
                // Dying next to the player alone is a fight they were in.
                if !together && distance > IN_FIGHT_M {
                    continue;
                }
                of += 1;
                let nearest = habits::nearest_teammate(self.input, story, id, m.t);
                if role.is_none_or(|role| role == Role::Late)
                    && distance > TOO_FAR_M
                    && nearest.is_some_and(|d| d > ALONE_M)
                    && !self.lurking(id, m.t)
                    && self.idle(story, id, m.t)
                {
                    away.push(Ref {
                        // The fight was someone else's.
                        duel: None,
                        ..Ref::moment(story, m)
                    });
                }
            }
            far.push(away);
        }
        let count = far.iter().map(Vec::len).sum();
        // One moment a round, the rounds that cost most teammates first.
        far.sort_by_key(|away| std::cmp::Reverse(away.len()));
        let refs = far.into_iter().filter_map(|away| away.into_iter().next());
        let mut reading = Reading::share(count, of, refs.collect())?;
        // Without the map's walls nobody can tell a lurk from being late.
        reading.harmless = self.input.walls.is_none();
        Some(reading)
    }

    /// How far away the enemy in a kill was, when it was a gunfight.
    fn range(&self, m: &Moment) -> Option<f64> {
        let gun = m.weapon.as_str().filter(|&gun| gun != "Melee");
        let (killer, victim, _) = (m.player?, m.victim?, gun?);
        habits::apart(self.input, killer, victim, m.t)
    }

    fn long_range(&self, id: Id) -> Option<Reading> {
        let deaths = self.deaths(id);
        let long = |m: &Moment| self.range(m).is_some_and(|d| d >= LONG_M);
        let refs: Vec<_> = deaths.iter().filter(|(_, m)| long(m)).collect();
        let kills: Vec<_> = self
            .kills(id)
            .filter(|(_, m)| self.range(m).is_some())
            .collect();
        let won = kills.iter().filter(|(_, m)| long(m)).count();
        let (lost, of) = (refs.len(), deaths.len());
        let refs = refs.into_iter().map(|(s, m)| Ref::moment(s, m)).collect();
        let mut reading = Reading::share(lost, of, refs)?;
        // Someone who takes every fight from far away also dies from far away.
        let rate = |won: usize, lost: usize| won as f64 / (won + lost).max(1) as f64;
        let (far, near) = (rate(won, lost), rate(kills.len() - won, of - lost));
        reading.harmless = lost == 0 || far >= near;
        reading.note = format!("won {} of {} from there", won, won + lost);
        Some(reading)
    }

    fn sniped(&self, id: Id) -> Option<Reading> {
        let deaths = self.deaths(id);
        let sniper = |m: &Moment| {
            m.weapon.as_str().is_some_and(|gun| SNIPERS.contains(&gun))
                && self.range(m).is_some_and(|d| d >= SNIPED_M)
        };
        let refs: Vec<_> = deaths
            .iter()
            .filter(|(_, m)| sniper(m))
            .map(|(s, m)| Ref::moment(s, m))
            .collect();
        Reading::share(refs.len(), deaths.len(), refs)
    }

    /// The first kill in a teammate's fight during a lurk.
    fn team_fight(&self, lurk: &Lurk) -> Option<i64> {
        let mine = team(self.input, lurk.player);
        let story = self.stories.iter().find(|s| Some(s.number) == lurk.round);
        let mate =
            |id: Option<Id>| id.is_some_and(|id| id != lurk.player && team(self.input, id) == mine);
        let mut moments = story?.moments.iter();
        let fight = moments.find(|m| {
            m.kind == Kind::Kill
                && (lurk.from..=lurk.to).contains(&m.t)
                && (mate(m.player) || mate(m.victim))
        });
        Some(fight?.t)
    }

    fn lurk_ref(&self, lurk: &Lurk) -> Ref {
        lurk.ended.clone().unwrap_or_else(|| Ref {
            round: lurk.round,
            t: self.team_fight(lurk).unwrap_or(lurk.to),
            duel: None,
        })
    }

    /// Whether a lurk says anything about what the player's lurks are worth: it got something, cost
    /// their life, or left the team a player short in a fight.
    fn counts(&self, lurk: &Lurk) -> bool {
        // A fight that was over at once left no time to do anything about it.
        let time = lurk.fight_ms.is_none_or(|ms| ms >= QUICK_MS);
        lurk.impact
            || lurk.ended.is_some()
            || (time && !lurk.joined && self.team_fight(lurk).is_some())
    }

    /// Whether a player's lurks do anything for the team. Compared with nothing: many players never
    /// lurk at all.
    fn lurking_impact(&self, id: Id, board: &mut Board) {
        let judged: Vec<_> = self.lurks.iter().filter(|l| self.counts(l)).collect();
        let mine: Vec<_> = judged.iter().copied().filter(|l| l.player == id).collect();
        let (paid, idle): (Vec<&Lurk>, Vec<&Lurk>) = mine.iter().copied().partition(|l| l.impact);
        let of = mine.len();
        if of == 0 {
            return;
        }
        let others = judged.iter().filter(|l| l.player != id);
        let (all, good) = others.fold((0, 0), |sum, l| (sum.0 + 1, sum.1 + usize::from(l.impact)));
        let kills = paid.iter().filter(|l| l.killed).count();
        let verdict = lurker(paid.len(), kills, idle.len());
        let (bad, good_lurker) = (verdict == Some(false), verdict == Some(true));
        let value = paid.len() as f64 / of as f64;
        let lobby = (all > 0).then(|| good as f64 / all as f64);
        let refs = |lurks: &[&Lurk]| lurks.iter().map(|l| self.lurk_ref(l)).collect::<Vec<_>>();
        board.measures.push(json!({
            "player_id": pid(id), "section": "team", "kind": "lurk_impact",
            "value": round(value, 5), "lobby": lobby.map(|v| round(v, 5)), "unit": "rate",
            "count": paid.len(), "of": of,
            "verdict": match (bad, good_lurker) {
                (true, _) => "worse",
                (_, true) => "better",
                _ if of < FEW_LURKS => "thin",
                _ => "even",
            },
            "refs": moments(&refs(&idle)),
        }));
        if !bad && !good_lurker {
            return;
        }
        let tip = Tip {
            kind: if bad { "lurk_no_impact" } else { "lurk_impact" },
            fix: bad,
            severity: (0.4 + 0.15 * (of - FEW_LURKS.min(of)) as f64).min(1.0),
            title: if bad {
                "Lurks without impact".into()
            } else {
                "Lurks that paid off".into()
            },
            detail: if bad {
                format!("{} of {of} lurks got no kill, damage or pull", idle.len())
            } else {
                format!("{} of {of} lurks got a kill, damage or a pull", paid.len())
            },
            value,
            lobby: None,
            unit: "rate",
            count: Some(if bad { idle.len() } else { paid.len() }),
            of: Some(of),
            opponent: None,
            refs: refs(if bad { &idle } else { &paid }),
        };
        board.tips.entry(id).or_default().push(tip);
    }

    /// Kills and deaths with none of the player's own abilities used just before.
    fn no_ability(&self, id: Id) -> Option<Reading> {
        let casts: Vec<_> = self
            .rows("casts", id)
            .filter_map(|c| c["t_ms"].as_i64())
            .collect();
        let without = |m: &Moment| !casts.iter().any(|t| (m.t - HELPED_MS..m.t).contains(t));
        let deaths = self.deaths(id);
        let kills: Vec<_> = self.kills(id).collect();
        let refs: Vec<_> = deaths.iter().filter(|(_, m)| without(m)).collect();
        let count = refs.len() + kills.iter().filter(|(_, m)| without(m)).count();
        let refs = refs.iter().map(|(s, m)| Ref::moment(s, m)).collect();
        Reading::share(count, deaths.len() + kills.len(), refs)
    }

    /// Duels where both fired and the enemy fired first. Those the player lost come first.
    fn shot_second(&self, id: Id) -> Option<Reading> {
        let first = |row: &Value| row["first_shot_ms"].as_i64();
        let lost: Vec<_> = self
            .deaths(id)
            .iter()
            .filter_map(|(_, m)| duel_id(m.duel))
            .collect();
        let me = pid(id);
        let theirs: BTreeMap<_, _> = list(&self.insights["engagements"])
            .iter()
            .filter(|row| row["opponent_id"] == me.as_str())
            .filter_map(|row| Some((row["duel_id"].as_str()?, first(row)?)))
            .collect();
        let (mut of, mut second) = (0, Vec::new());
        for row in self.rows("engagements", id) {
            let Some((duel, mine)) = row["duel_id"].as_str().zip(first(row)) else {
                continue;
            };
            let Some(&theirs) = theirs.get(duel) else {
                continue;
            };
            of += 1;
            if theirs < mine {
                second.push((!lost.iter().any(|d| d == duel), row));
            }
        }
        second.sort_by_key(|(won, _)| *won);
        let refs = second
            .iter()
            .filter_map(|(_, row)| Ref::row(row, "first_shot_ms"));
        Reading::share(second.len(), of, refs.collect())
    }

    fn kast(&self, id: Id) -> Option<Reading> {
        let rounds = || self.stories.iter().filter(|s| s.present.contains(&id));
        Reading::share(
            rounds().filter(|s| s.kast(id)).count(),
            rounds().count(),
            Vec::new(),
        )
    }

    /// Whether the player had the enemy on screen when they came into view, on the map itself.
    /// Being flanked isn't an aim mistake, and nor is what happens in Iso's arena.
    fn fair(&self, id: Id, row: &Value) -> bool {
        let time = |key: &str| row[key].as_i64();
        row["placement_deg"]
            .as_f64()
            .is_none_or(|deg| deg <= ON_SCREEN_DEG)
            && ["first_sight_ms", "first_shot_ms"]
                .into_iter()
                .filter_map(time)
                .all(|t| !habits::elsewhere(self.input, id, t))
    }

    /// The median of one of the aim numbers. `worst` picks the rows that show the problem best.
    fn aim(&self, id: Id, read: impl Fn(&Value) -> Option<f64>) -> Option<Reading> {
        let mut rows: Vec<_> = self
            .rows("engagements", id)
            .filter(|row| self.fair(id, row))
            .filter_map(|row| Some((read(row)?, Ref::row(row, "first_shot_ms")?)))
            .collect();
        rows.sort_by(|a, b| b.0.total_cmp(&a.0));
        let values: Vec<_> = rows.iter().map(|(v, _)| *v).collect();
        Some(Reading {
            value: habits::median(values.clone())?,
            of: rows.len(),
            values,
            good: rows.iter().rev().map(|(_, r)| r.clone()).collect(),
            refs: rows.into_iter().map(|(_, r)| r).collect(),
            ..Reading::default()
        })
    }

    /// Hits and count of the first shots a player took after turning onto an enemy. With `early`,
    /// only those before the crosshair settled.
    fn flicks(&self, id: Id, early: bool) -> (usize, usize) {
        let shots = self.rows("engagements", id).filter(|row| {
            let fired = row["flick"]["fired_early"].as_bool();
            fired.is_some_and(|fired| fired || !early)
        });
        shots.fold((0, 0), |(hits, all), row| {
            (hits + usize::from(row["hit"] == true), all + 1)
        })
    }

    fn fired_early(&self, id: Id) -> Option<Reading> {
        let (hits, early) = self.flicks(id, true);
        let (_, all) = self.flicks(id, false);
        let refs = self
            .rows("engagements", id)
            .filter(|row| row["flick"]["fired_early"] == true)
            .filter_map(|row| Ref::row(row, "first_shot_ms"));
        let mut reading = Reading::share(early, all, refs.collect())?;
        // Nearly everyone fires before settling. It's only a problem for someone it makes miss.
        let others = self
            .ids()
            .filter(|&o| o != id)
            .map(|o| self.flicks(o, false));
        let (landed, fired) = others.fold((0, 0), |sum, o| (sum.0 + o.0, sum.1 + o.1));
        reading.harmless = early == 0 || fired == 0 || hits * fired >= landed * early;
        if early > 0 && fired > 0 {
            let rate = |hits: usize, of: usize| percent(hits as f64 / of as f64);
            reading.note = format!("hit {}, lobby {}", rate(hits, early), rate(landed, fired));
        }
        Some(reading)
    }

    /// Tips that stand on their own, without the lobby to compare with.
    fn alone(&self, id: Id, players: &[Value]) -> Vec<Tip> {
        let mut tips = Vec::new();
        let tip = |kind, fix, severity: f64, title: String, detail: String, value: f64, refs| Tip {
            kind,
            fix,
            severity: severity.min(1.0),
            title,
            detail,
            value,
            lobby: None,
            unit: "count",
            count: None,
            of: None,
            opponent: None,
            refs,
        };

        if let Some(spot) = habits::death_spots(self.input, self.stories, id).first() {
            let count = spot.deaths.len();
            if count >= 3 {
                tips.push(tip(
                    "death_spot",
                    true,
                    0.4 + 0.2 * (count - 3) as f64,
                    "Dying in the same spot".into(),
                    match spot.side.as_str() {
                        "attack" => format!("{count} deaths in one place on attack"),
                        "defense" => format!("{count} deaths in one place on defense"),
                        _ => format!("{count} deaths in one place"),
                    },
                    count as f64,
                    spot.deaths.iter().map(|(s, m)| Ref::moment(s, m)).collect(),
                ));
            }
        }

        let mut blinded = [0usize; 2];
        let mut own_flashes = Vec::new();
        for cast in self.rows("casts", id) {
            for effect in list(&cast["effects"]) {
                // Too short a blind to notice doesn't count.
                let felt = |target: &&Value| {
                    target["value"].as_f64().unwrap_or_default() * 1000.0 >= FELT_MS as f64
                };
                let count = match list(&effect["targets"]) {
                    [] => effect["value"]
                        .as_f64()
                        .unwrap_or_default()
                        .clamp(0.0, 10.0) as usize,
                    targets => targets.iter().filter(felt).count(),
                };
                if effect["stat"] == "EnemiesBlinded" {
                    blinded[0] += count;
                } else if effect["stat"] == "AlliesBlinded" && count > 0 {
                    blinded[1] += count;
                    own_flashes.extend(Ref::row(cast, "t_ms"));
                }
            }
        }
        let [enemies, allies] = blinded;
        if allies >= 3 && allies * 2 >= enemies {
            tips.push(tip(
                "team_flash",
                true,
                allies as f64 / (enemies + allies) as f64,
                "Team flashing".into(),
                format!("Flashed {allies} teammates, {enemies} enemies"),
                allies as f64,
                own_flashes,
            ));
        }

        let player = players.iter().find(|p| p["player_id"] == pid(id));
        let sides = player.map_or(&Value::Null, |p| &p["sides"]);
        let adr = |side: &str| {
            let side = &sides[side];
            side["adr"]
                .as_f64()
                .filter(|_| side["rounds"].as_u64() >= Some(8))
        };
        if let (Some(attack), Some(defense)) = (adr("attack"), adr("defense")) {
            let (weak, low, high) = if attack < defense {
                ("attack", attack, defense)
            } else {
                ("defense", defense, attack)
            };
            let damage = |id: Id| -> Vec<(f64, &Story)> {
                self.stories
                    .iter()
                    .filter(|s| s.present.contains(&id))
                    .filter(|s| s.sides.get(team(self.input, id)).is_some_and(|v| v == weak))
                    .map(|s| (s.damage.get(&id).copied().unwrap_or_default(), s))
                    .collect()
            };
            let mut rounds = damage(id);
            let others = self.ids().filter(|&o| o != id).flat_map(damage);
            let others: Vec<_> = others.map(|(damage, _)| damage).collect();
            let lobby = others.iter().sum::<f64>() / others.len().max(1) as f64;
            let error = deviation(&others) / (rounds.len() as f64).sqrt();
            // Being better on one side is only a problem if the other is poor for this match.
            if high - low >= 40.0 && lobby - low >= CLEAR * error {
                rounds.sort_by(|a, b| a.0.total_cmp(&b.0));
                let refs = rounds
                    .iter()
                    .map(|(_, s)| {
                        let died = s
                            .moments
                            .iter()
                            .find(|m| m.is_death() && m.victim == Some(id));
                        died.map_or(
                            Ref {
                                round: Some(s.number),
                                t: s.live,
                                duel: None,
                            },
                            |m| Ref::moment(s, m),
                        )
                    })
                    .collect();
                tips.push(Tip {
                    unit: "per_round",
                    lobby: Some(lobby),
                    ..tip(
                        "weak_side",
                        true,
                        (high - low) / 120.0,
                        format!("Low impact on {weak}"),
                        format!("{low:.0} damage a round, lobby {lobby:.0}; {high:.0} on the other side"),
                        low,
                        refs,
                    )
                });
            }
        }

        let clutches: Vec<_> = self
            .stories
            .iter()
            .flat_map(|s| s.clutches.iter().map(move |c| (s, c)))
            .filter(|(_, c)| c.player == id)
            .collect();
        // The spike or the clock can win a round the last player did nothing in.
        let acted = |s: &Story, since: i64| {
            let mut after = s.moments.iter().filter(|m| m.t > since);
            after.any(|m| m.player == Some(id) && matches!(m.kind, Kind::Kill | Kind::Defuse))
        };
        let mut won: Vec<_> = clutches
            .iter()
            .filter(|(s, c)| c.won && acted(s, c.t))
            .collect();
        won.sort_by_key(|(_, c)| std::cmp::Reverse(c.enemies));
        if let Some((_, best)) = won.first() {
            tips.push(Tip {
                count: Some(won.len()),
                of: Some(clutches.len()),
                ..tip(
                    "clutch",
                    false,
                    won.iter().map(|(_, c)| 0.3 * c.enemies as f64 - 0.1).sum(),
                    "Clutch".into(),
                    match won.len() {
                        1 => format!("Won a 1v{}", best.enemies),
                        count => format!("Won {count}, best 1v{}", best.enemies),
                    },
                    won.len() as f64,
                    won.iter()
                        .map(|(s, c)| Ref {
                            round: Some(s.number),
                            t: c.t,
                            duel: None,
                        })
                        .collect(),
                )
            });
        }

        let mut big: Vec<_> = self
            .stories
            .iter()
            .map(|s| (s.kills(id), s))
            .filter(|(kills, _)| *kills >= 3)
            .collect();
        big.sort_by_key(|(kills, _)| std::cmp::Reverse(*kills));
        if let Some((most, _)) = big.first() {
            let rounds = if big.len() == 1 { "round" } else { "rounds" };
            let refs = big
                .iter()
                .filter_map(|(_, s)| {
                    let mut kills = s.moments.iter().filter(|m| m.kind == Kind::Kill);
                    Some(Ref::moment(s, kills.find(|m| m.player == Some(id))?))
                })
                .collect();
            tips.push(tip(
                "multikill",
                false,
                big.iter().map(|(kills, _)| 0.3 * (kills - 2) as f64).sum(),
                "Multikill rounds".into(),
                format!("{} {rounds} with 3+ kills, best {most}", big.len()),
                big.len() as f64,
                refs,
            ));
        }
        tips
    }

    /// Guns a player hit with much more or less often than the rest of the lobby did, in duels.
    /// Shots at walls, drones and nobody in particular say nothing about aim.
    fn guns(&self, tips: &mut BTreeMap<Id, Vec<Tip>>) {
        let mut fired: BTreeMap<(&str, Id), Vec<&Value>> = BTreeMap::new();
        for row in list(&self.insights["shots"]) {
            let id = row["player_id"].as_str().and_then(parse_pid);
            if let Some((gun, id)) = row["weapon"].as_str().zip(id) {
                fired.entry((gun, id)).or_default().push(row);
            }
        }
        let hits = |rows: &[&Value]| rows.iter().filter(|r| r["hit"] == true).count();
        for (&(gun, id), rows) in &fired {
            let others = fired.iter().filter(|((g, o), _)| *g == gun && *o != id);
            let (all, landed) = others.fold((0, 0), |sum, (_, rows)| {
                (sum.0 + rows.len(), sum.1 + hits(rows))
            });
            let (shots, hits) = (rows.len(), hits(rows));
            if gun == "Melee" || shots < 40 || all < 80 {
                continue;
            }
            let (mine, lobby) = (hits as f64 / shots as f64, landed as f64 / all as f64);
            if (mine - lobby).abs() < CLEAR * share_error(lobby, all, shots) {
                continue;
            }
            let fix = mine < lobby;
            let lost = self.deaths(id).into_iter().filter(|_| fix);
            let won = self.kills(id).filter(|(_, m)| !fix && m.weapon == gun);
            let used = |m: &Moment| {
                let duel = duel_id(m.duel);
                duel.is_some_and(|d| rows.iter().any(|r| r["duel_id"] == d.as_str()))
            };
            let refs = lost
                .filter(|(_, m)| used(m))
                .chain(won)
                .map(|(s, m)| Ref::moment(s, m))
                .collect();
            tips.entry(id).or_default().push(Tip {
                kind: if fix { "weapon_weak" } else { "weapon_strong" },
                fix,
                severity: ((mine - lobby).abs() / 0.15).min(1.0) * (shots as f64 / 80.0).min(1.0),
                title: if fix {
                    format!("Missing with {gun}")
                } else {
                    format!("Sharp with {gun}")
                },
                detail: format!("{} of shots hit, lobby {}", percent(mine), percent(lobby)),
                value: mine,
                lobby: Some(lobby),
                unit: "rate",
                count: Some(hits),
                of: Some(shots),
                opponent: None,
                refs,
            });
        }
    }
}

fn of(reading: &Reading) -> String {
    format!("{} of {}", reading.count.unwrap_or_default(), reading.of)
}

/// Tips about the same underlying problem. Only the strongest of each group is shown.
fn group(kind: &'static str) -> &'static str {
    match kind {
        "untraded_deaths" | "isolated_deaths" | "far_on_attack" => "support",
        "weapon_weak" | "moving_shots" => "accuracy",
        "slow_reaction" | "poor_placement" => "ready",
        other => other,
    }
}

/// Whether two thirds of a player's lurks got something, or nothing, when there are enough to say.
/// Two lurks with a kill each are enough to praise.
fn lurker(paid: usize, kills: usize, idle: usize) -> Option<bool> {
    let of = paid + idle;
    if idle >= FEW_LURKS && idle * 3 >= of * 2 {
        Some(false)
    } else if (of >= FEW_LURKS || kills >= 2) && paid * 3 >= of * 2 {
        Some(true)
    } else {
        None
    }
}

/// Dying to snipers and dying from far away are one problem when they are mostly the same deaths.
/// Expects the strongest tip first.
fn one_range_tip(tips: &mut Vec<Tip>) {
    let of = |kind: &str| tips.iter().position(|t| t.kind == kind);
    let (Some(a), Some(b)) = (of("long_range_deaths"), of("sniper_deaths")) else {
        return;
    };
    let same = tips[a].refs.iter();
    let same = same.filter(|x| tips[b].refs.iter().any(|y| y.t == x.t));
    if same.count() * 2 >= tips[a].refs.len().min(tips[b].refs.len()) {
        tips.remove(a.max(b));
    }
}

pub fn insights(
    input: &Inputs,
    insights: &Value,
    findings: &Value,
    plays: &[Play],
    stories: &[Story],
    players: &[Value],
) -> (Vec<Value>, Vec<Value>) {
    let it = Context {
        input,
        insights,
        lurks: list(&findings["findings"])
            .iter()
            .filter_map(Lurk::read)
            .collect(),
        plays,
        stories,
    };
    let mut board = Board::default();
    let mut add = |rule: Rule, readings| compare(&rule, &readings, |_, _| true, &mut board);
    let share = Rule {
        fix: None,
        strength: None,
        measure: None,
        judged: true,
        higher_is_worse: true,
        scale: 0.4,
        enough: 10,
        least: FEW,
        unit: "rate",
        detail: |r, _| of(r),
    };
    add(
        Rule {
            fix: Some(("untraded_deaths", "Dying untraded")),
            measure: Some(("team", "untraded_deaths")),
            detail: |r, lobby| format!("{} deaths not traded, lobby {}", of(r), percent(lobby)),
            ..share
        },
        it.readings(|id| it.untraded(id)),
    );
    add(
        Rule {
            fix: Some(("isolated_deaths", "Poor spacing")),
            measure: Some(("team", "isolated_deaths")),
            detail: |r, lobby| {
                let lobby = percent(lobby);
                format!(
                    "{} deaths over {ALONE_M:.0} m from a teammate, lobby {lobby}",
                    of(r)
                )
            },
            ..share
        },
        it.readings(|id| it.isolated(id)),
    );
    add(
        Rule {
            fix: Some(("first_deaths", "Dying first")),
            measure: Some(("team", "first_deaths")),
            scale: 0.2,
            detail: |r, lobby| {
                format!("First to die in {} rounds, lobby {}", of(r), percent(lobby))
            },
            ..share
        },
        it.readings(|id| it.firsts(id, true)),
    );
    add(
        Rule {
            strength: Some(("first_kills", "First bloods")),
            higher_is_worse: false,
            scale: 0.15,
            detail: |r, _| format!("First kill in {} rounds", of(r)),
            ..share
        },
        it.readings(|id| it.firsts(id, false)),
    );
    add(
        Rule {
            fix: Some(("moving_shots", "Movement inaccuracy")),
            measure: Some(("duels", "moving_shots")),
            least: 15,
            scale: 0.2,
            enough: 30,
            detail: |r, _| match &*r.note {
                "" => format!("{} of opening shots", percent(r.value)),
                note => format!("{} of opening shots; {note}", percent(r.value)),
            },
            ..share
        },
        it.readings(|id| it.moving(id)),
    );
    add(
        Rule {
            fix: Some(("low_headshots", "Low headshot rate")),
            measure: Some(("duels", "headshots")),
            least: 20,
            strength: Some(("headshots", "Headshots")),
            higher_is_worse: false,
            scale: 0.2,
            enough: 40,
            detail: |r, lobby| format!("{} headshots, lobby {}", percent(r.value), percent(lobby)),
            ..share
        },
        it.readings(|id| it.headshots(id)),
    );
    add(
        Rule {
            strength: Some(("trade_kills", "Trade kills")),
            higher_is_worse: false,
            scale: 0.2,
            detail: |r, _| format!("Traded a teammate {} times", r.count.unwrap_or_default()),
            ..share
        },
        it.readings(|id| it.trade_kills(id)),
    );
    add(
        Rule {
            fix: Some(("missed_trades", "Missed trades")),
            measure: Some(("team", "missed_trades")),
            detail: |r, lobby| {
                format!(
                    "{} nearby teammate deaths not traded, lobby {}",
                    of(r),
                    percent(lobby)
                )
            },
            ..share
        },
        it.readings(|id| it.missed_trades(id)),
    );
    add(
        Rule {
            strength: Some(("kast", "Impact every round")),
            higher_is_worse: false,
            scale: 0.3,
            detail: |r, lobby| format!("{} KAST, lobby {}", percent(r.value), percent(lobby)),
            ..share
        },
        it.readings(|id| it.kast(id)),
    );
    add(
        Rule {
            fix: Some(("fired_early", "Shooting mid-flick")),
            enough: 12,
            detail: |r, _| {
                format!(
                    "{} flicks fired before the crosshair settled; {}",
                    of(r),
                    r.note
                )
            },
            ..share
        },
        it.readings(|id| it.fired_early(id)),
    );
    add(
        Rule {
            fix: Some(("overshoot", "Overflicking")),
            measure: Some(("duels", "overshoot")),
            scale: 2.0,
            enough: 12,
            unit: "heads",
            detail: |r, lobby| format!("{:.1} head widths past, lobby {lobby:.1}", r.value),
            ..share
        },
        // The aim metrics count in head radii.
        it.readings(|id| {
            it.aim(id, |row| {
                Some(row["flick"]["overshoot_heads"].as_f64()? / 2.0)
            })
        }),
    );
    add(
        Rule {
            fix: Some(("slow_reaction", "Slow to react")),
            measure: Some(("duels", "reaction")),
            strength: Some(("fast_reaction", "Quick reactions")),
            scale: 150.0,
            enough: 10,
            unit: "ms",
            detail: |r, lobby| format!("{:.0} ms, lobby {lobby:.0} ms", r.value),
            ..share
        },
        it.readings(|id| it.aim(id, |row| row["reaction_ms"].as_f64())),
    );
    add(
        Rule {
            fix: Some(("poor_placement", "Poor crosshair placement")),
            measure: Some(("duels", "placement")),
            least: 13,
            strength: Some(("good_placement", "Crosshair placement")),
            scale: 10.0,
            enough: 25,
            unit: "heads",
            detail: |r, lobby| {
                format!(
                    "{:.1} head widths off at first sight, lobby {lobby:.1}",
                    r.value
                )
            },
            ..share
        },
        it.readings(|id| it.aim(id, |row| Some(row["placement_heads"].as_f64()? / 2.0))),
    );
    add(
        Rule {
            fix: Some(("far_on_attack", "Late to the fight")),
            measure: Some(("team", "far_on_attack")),
            detail: |r, lobby| {
                let lobby = percent(lobby);
                let of = of(r);
                format!(
                    "Alone and over {TOO_FAR_M:.0} m away in {of} team fights lost, lobby {lobby}"
                )
            },
            ..share
        },
        it.readings(|id| it.far_on_attack(id)),
    );
    add(
        Rule {
            fix: Some(("no_ability", "Fighting without util")),
            measure: Some(("abilities", "no_ability")),
            scale: 0.25,
            detail: |r, lobby| {
                let seconds = HELPED_MS / 1000;
                let of = of(r);
                let lobby = percent(lobby);
                format!("No util in the {seconds} s before {of} kills and deaths, lobby {lobby}")
            },
            ..share
        },
        it.readings(|id| it.no_ability(id)),
    );
    add(
        Rule {
            fix: Some(("long_range_deaths", "Losing long-range duels")),
            measure: Some(("duels", "long_range_deaths")),
            detail: |r, lobby| {
                let (of, lobby) = (of(r), percent(lobby));
                format!(
                    "{of} deaths from {LONG_M:.0} m or more, lobby {lobby}; {}",
                    r.note
                )
            },
            ..share
        },
        it.readings(|id| it.long_range(id)),
    );
    add(
        Rule {
            measure: Some(("duels", "shot_second")),
            judged: false,
            ..share
        },
        it.readings(|id| it.shot_second(id)),
    );
    // A team that is ahead more often also dies ahead more often, so only teammates compare.
    let teammates = |a: Id, b: Id| team(input, a) == team(input, b);
    compare(
        &Rule {
            fix: Some(("leads_lost", "Dying with man advantage")),
            measure: Some(("team", "leads_lost")),
            detail: |r, mates| {
                let mates = percent(mates);
                format!("{} deaths with man advantage, teammates {mates}", of(r))
            },
            ..share
        },
        &it.readings(|id| it.leads_lost(id)),
        teammates,
        &mut board,
    );
    // Only teammates faced the same snipers.
    compare(
        &Rule {
            fix: Some(("sniper_deaths", "Peeking snipers")),
            measure: Some(("duels", "sniper_deaths")),
            scale: 0.3,
            detail: |r, mates| {
                let mates = percent(mates);
                format!("{} deaths to a sniper, teammates {mates}", of(r))
            },
            ..share
        },
        &it.readings(|id| it.sniped(id)),
        teammates,
        &mut board,
    );
    for id in it.ids() {
        it.lurking_impact(id, &mut board);
    }
    let Board { mut tips, measures } = board;
    it.guns(&mut tips);
    for id in it.ids() {
        tips.entry(id).or_default().extend(it.alone(id, players));
    }

    let mut out = Vec::new();
    for (id, mut tips) in tips {
        tips.retain(|t| t.severity >= WORTH_SAYING && (!t.fix || t.refs.len() >= LEAST_REFS));
        tips.sort_by(|a, b| b.fix.cmp(&a.fix).then(b.severity.total_cmp(&a.severity)));
        one_range_tip(&mut tips);
        let mut groups = Vec::new();
        tips.retain(|t| {
            let fresh = !groups.contains(&group(t.kind));
            groups.push(group(t.kind));
            fresh
        });
        let (fixes, strengths): (Vec<_>, Vec<_>) = tips.into_iter().partition(|t| t.fix);
        let shown = fixes.into_iter().take(MOST_FIXES);
        out.extend(
            shown
                .chain(strengths.into_iter().take(MOST_STRENGTHS))
                .map(|tip| doc(id, tip)),
        );
    }
    (out, measures)
}

fn doc(id: Id, tip: Tip) -> Value {
    json!({
        "id": format!("{}:{}", pid(id), tip.kind), "kind": tip.kind, "player_id": pid(id),
        "tone": if tip.fix { "fix" } else { "strength" }, "severity": round(tip.severity, 2),
        "title": tip.title, "detail": tip.detail, "value": round(tip.value, 5),
        "lobby": tip.lobby.map(|v| round(v, 5)), "unit": tip.unit, "count": tip.count, "of": tip.of,
        "opponent_id": tip.opponent.map(pid),
        "refs": moments(&tip.refs),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const RULE: Rule = Rule {
        fix: Some(("overshoot", "Overshooting")),
        strength: Some(("steady", "Steady")),
        measure: Some(("duels", "overshoot")),
        judged: true,
        higher_is_worse: true,
        scale: 0.5,
        enough: 20,
        least: 10,
        unit: "rate",
        detail: |r, lobby| format!("{} against {}", percent(r.value), percent(lobby)),
    };

    fn compared(readings: [(Id, f64, usize); 3], harmless: bool) -> Board {
        let mut board = Board::default();
        let moment = Ref {
            round: Some(1),
            t: 0,
            duel: None,
        };
        let reading = |(id, value, of)| {
            let reading = Reading {
                value,
                of,
                harmless,
                refs: vec![moment.clone(); 7],
                ..Reading::default()
            };
            (id, reading)
        };
        compare(
            &RULE,
            &readings.map(reading).into(),
            |_, _| true,
            &mut board,
        );
        board
    }

    fn verdicts(board: &Board) -> Vec<&str> {
        let rows = board.measures.iter();
        rows.map(|m| m["verdict"].as_str().unwrap()).collect()
    }

    #[test]
    fn a_tip_compares_a_player_with_the_others_by_how_much_they_did() {
        let board = compared([(1, 0.9, 20), (2, 0.5, 60), (3, 0.1, 20)], false);
        let tip = &board.tips[&1][0];
        assert_eq!((tip.kind, tip.fix), ("overshoot", true));
        assert!((tip.lobby.unwrap() - 0.4).abs() < 1e-9);
        assert_eq!(tip.severity, 1.0);
        assert_eq!(tip.detail, "90% against 40%");
        let better = &board.tips[&3][0];
        assert_eq!((better.kind, better.fix), ("steady", false));
        assert_eq!(verdicts(&board), ["worse", "even", "better"]);
        assert_eq!(board.measures[0]["refs"].as_array().unwrap().len(), 5);
    }

    #[test]
    fn a_gap_that_could_be_luck_is_no_tip() {
        // One standard error is about 0.16 for the first, and 0.05 with ten times as many.
        let board = compared([(1, 0.6, 10), (2, 0.4, 100), (3, 0.4, 100)], false);
        assert!(!board.tips.contains_key(&1));
        assert_eq!(verdicts(&board)[0], "even");
        let board = compared([(1, 0.6, 100), (2, 0.4, 100), (3, 0.4, 100)], false);
        assert!(board.tips.contains_key(&1));
    }

    #[test]
    fn little_to_go_on_weakens_a_tip_and_less_drops_it() {
        let board = compared([(1, 0.9, 10), (2, 0.4, 60), (3, 0.9, 9)], false);
        // Half of what's enough, so half as strong as the gap alone would make it.
        let gap = 0.9 - (0.4 * 60.0 + 0.9 * 9.0) / 69.0;
        assert!((board.tips[&1][0].severity - gap / 0.5 * 0.5).abs() < 1e-9);
        assert!(!board.tips.contains_key(&3));
        assert_eq!(verdicts(&board)[2], "thin");
    }

    #[test]
    fn luck_is_smaller_with_more_cases_and_never_nothing() {
        assert!((share_error(0.5, 1000, 25) - 0.1).abs() < 1e-3);
        assert!(share_error(0.0, 10, 10) > 0.05);
        // A median spreads about a quarter more than a mean does.
        let values: Vec<f64> = (-50..=50).map(f64::from).collect();
        let error = median_error(&values, 100);
        assert!((error - 1.2533 * 1.4826 * 25.0 / 10.0).abs() < 1e-9);
        assert!(median_error(&[0.0, 0.0, 0.0, 4.0], 4) > 0.0);
    }

    #[test]
    fn half_a_percent_rounds_up() {
        assert_eq!(percent(1.0 / 40.0), "3%");
        assert_eq!(percent(5.0 / 11.0), "45%");
    }

    #[test]
    fn a_harmless_habit_is_no_problem_but_can_still_be_a_strength() {
        let board = compared([(1, 0.9, 20), (2, 0.5, 60), (3, 0.1, 20)], true);
        assert!(!board.tips.contains_key(&1));
        assert!(board.tips.contains_key(&3));
        assert_eq!(verdicts(&board), ["even", "even", "better"]);
    }

    #[test]
    fn a_problem_seen_twice_is_not_called_worse() {
        let mut readings: BTreeMap<Id, Reading> = BTreeMap::new();
        let moment = Ref {
            round: Some(1),
            t: 0,
            duel: None,
        };
        for (id, count) in [(1, 2), (2, 4), (3, 0)] {
            let refs = vec![moment.clone(); count];
            readings.insert(id, Reading::share(count, 20, refs).unwrap());
        }
        readings.insert(4, Reading::share(0, 200, Vec::new()).unwrap());
        let mut board = Board::default();
        compare(&RULE, &readings, |_, _| true, &mut board);
        assert_eq!(verdicts(&board)[..2], ["even", "worse"]);
    }

    #[test]
    fn lurks_are_judged_by_what_most_of_them_got() {
        assert_eq!(lurker(1, 1, 4), Some(false));
        assert_eq!(lurker(2, 1, 1), Some(true));
        assert_eq!(lurker(2, 1, 2), None);
        // Too few to blame, and enough to praise only with kills.
        assert_eq!(lurker(0, 0, 2), None);
        assert_eq!(lurker(2, 0, 0), None);
        assert_eq!(lurker(2, 2, 0), Some(true));
    }

    #[test]
    fn the_same_deaths_are_one_range_tip() {
        let tip = |kind, times: &[i64]| Tip {
            kind,
            fix: true,
            severity: 0.5,
            title: String::new(),
            detail: String::new(),
            value: 0.0,
            lobby: None,
            unit: "rate",
            count: None,
            of: None,
            opponent: None,
            refs: times
                .iter()
                .map(|&t| Ref {
                    round: None,
                    t,
                    duel: None,
                })
                .collect(),
        };
        let left = |far: &[i64], sniped: &[i64]| {
            let mut tips = vec![
                tip("sniper_deaths", sniped),
                tip("moving_shots", &[1]),
                tip("long_range_deaths", far),
            ];
            one_range_tip(&mut tips);
            tips.iter().map(|t| t.kind).collect::<Vec<_>>()
        };
        assert_eq!(
            left(&[1, 2, 3, 4], &[3, 4, 5]),
            ["sniper_deaths", "moving_shots"]
        );
        assert_eq!(left(&[1, 2, 3, 4], &[4, 5, 6]).len(), 3);
    }
}
