//! What happened around each death, for the viewer's coach to ask its questions of
//! (`viewer/src/libs/lure/tree.ts`, `docs/coach.md`). Nothing here says what went wrong.
//!
//! Whatever isn't known is null. Without a mesh of the map that is everything about who saw whom.

use crate::{
    fights::{watchers, watches, Fight, STEP_IN_MS},
    ground::{raised, units, HEAD},
    guides,
    habits::speed,
    insights::{gun, killing_blow, Inputs},
    lurk::Lurk,
    model::{integer, list, nearest, pid, position, round, text, timestamp, Id, Point},
    noise::heard_steps,
    sight::Walls,
    story::{duel_id, team, Kind, Moment, Story},
    watch::Watch,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// Running with a rifle, in units per second.
const RUN: f64 = 540.0;
/// A teammate this much higher, in units, can drop down.
const DROP: f64 = 100.0;
/// Teammates further than this from a trade aren't measured, in seconds.
const TRADE_LIMIT_S: f64 = 8.0;
/// How long before the fight someone had to be on a screen for it to be news, and how often it's
/// looked for. A multiple of the 125 ms every upload keeps.
const SEEN_MS: i64 = 5000;
/// What the team had seen of an enemy up to this long before the fight could still be acted on, and
/// it's looked for this far back from there.
const ACT_MS: i64 = 2000;
const SIDES_MS: i64 = 10_000;
const STEP_MS: i64 = 250;
/// Enemies on the player's screen this long before they died are the ones the death found.
const FOUND_MS: i64 = 3000;
/// No map is this wide, in units.
const OFF_MAP: f64 = 20_000.0;
/// Steps this long before the fight are heard for it, up to a second before it began.
const HEARD_MS: i64 = 5000;
/// The player's own last kill, and a teammate's death, are looked for this far back.
const KILL_MS: i64 = 5000;
/// Seen this long before is another peek than the one that ended it.
const EARLIER_MS: i64 = 2000;
/// Standing this close to where they were is the same place, in units.
const SAME_PLACE: f64 = 400.0;
/// Facing the same way, in degrees.
const SAME_WAY: f64 = 45.0;
/// Staying within this of a place, in units, for this long is holding it.
const HELD: f64 = 200.0;
const HELD_MS: i64 = 3000;
/// An ability this close to the player was used on their spot, in units.
const CLEARED: f64 = 600.0;
/// How far back along the player's own way cover is looked for.
const COVER_MS: i64 = 1500;
const COVER_STEP_MS: i64 = 25;
/// Cover within this walk is near by, in units.
const NEAR_COVER: f64 = 500.0;
/// How often it's asked who has the player on screen.
const DOUBLE_STEP_MS: i64 = 25;
/// Looking for a corner to peek around: enemies closer than this aren't peeked, it's this far beside
/// the player at most, and they step this far out of it at most.
const PEEK_FROM: f64 = 400.0;
const PEEK_MOST: f64 = 300.0;
const PEEK_OUT: f64 = 100.0;
const PEEK_STEP: f64 = 10.0;
const PEEK_RUN_UP: f64 = 100.0;
const PEEK_CLEAR: f64 = 60.0;
/// Heights below the eye that have to be clear to walk, and how uneven the floor may be.
const KNEE: f64 = 100.0;
const CHEST: f64 = 40.0;
const LEDGE: f64 = 50.0;
const SNIPERS: [&str; 4] = ["Operator", "Outlaw", "Marshal", "Tour de Force"];

/// What every player's hands and abilities were like, by time.
struct Kit(BTreeMap<(Id, &'static str), Vec<(i64, Value)>>);

/// The abilities with charges to count. Astra's stars are "passive".
const SLOTS: [&str; 4] = ["C", "Q", "E", "passive"];
const GUN: &str = "gun";
const ITEM: &str = "item";

impl Kit {
    fn new(input: &Inputs) -> Self {
        let mut rows: BTreeMap<_, Vec<_>> = BTreeMap::new();
        let owner = |e: &Value| {
            let body = integer(&e["character_net_guid"])?;
            input.players.owners.get(&body).copied()
        };
        for e in input.parsed.events("valorant_gun_state") {
            if let Some(id) = owner(e) {
                let state = json!(text(&e["state"]));
                rows.entry((id, GUN))
                    .or_default()
                    .push((timestamp(e), state));
            }
        }
        for e in input.parsed.events("valorant_equipped") {
            if let Some(id) = owner(e) {
                let item = json!(text(&e["item"]));
                rows.entry((id, ITEM))
                    .or_default()
                    .push((timestamp(e), item));
            }
        }
        for e in input.parsed.events("valorant_charges") {
            let slot = SLOTS
                .into_iter()
                .find(|slot| Some(*slot) == text(&e["slot"]));
            if let Some((id, slot)) = owner(e).zip(slot) {
                let left = json!(integer(&e["charges"]));
                rows.entry((id, slot))
                    .or_default()
                    .push((timestamp(e), left));
            }
        }
        for rows in rows.values_mut() {
            rows.sort_by_key(|&(t, _)| t);
        }
        Self(rows)
    }

    fn at(&self, id: Id, what: &'static str, t: i64) -> Option<&Value> {
        let rows = self.0.get(&(id, what))?;
        rows.iter()
            .rfind(|&&(at, _)| at <= t)
            .map(|(_, value)| value)
    }

    fn gun(&self, id: Id, t: i64) -> Option<&str> {
        text(self.at(id, GUN, t)?)
    }

    /// What was left of each ability, by slot.
    fn charges(&self, id: Id, t: i64) -> Value {
        let left = SLOTS.map(|slot| (slot, self.at(id, slot, t)));
        let known = left.iter().filter_map(|&(slot, left)| Some((slot, left?)));
        let known: serde_json::Map<_, _> =
            known.map(|(slot, n)| (slot.into(), n.clone())).collect();
        if known.is_empty() {
            Value::Null
        } else {
            Value::Object(known)
        }
    }
}

fn place(at: Point) -> Value {
    json!({"x": round(at.x, 1), "y": round(at.y, 1), "z": round(at.z, 1)})
}

fn head_of(input: &Inputs, id: Id, t: i64) -> Option<Point> {
    let track = input.tracks.get(&id)?;
    nearest(track, t)?;
    Some(input.stances.head(track, t))
}

fn seconds(ms: i64) -> f64 {
    round(ms as f64 / 1000.0, 2)
}

/// Times to look back through, latest first.
fn back(t: i64, length: i64, story: &Story) -> impl Iterator<Item = i64> + '_ {
    let last = (t - 1).div_euclid(STEP_MS);
    (0..)
        .map(move |i| (last - i) * STEP_MS)
        .take_while(move |&at| at >= t - length && at > story.live)
}

struct Death<'a> {
    input: &'a Inputs<'a>,
    kit: &'a Kit,
    story: &'a Story,
    moment: &'a Moment,
    me: Id,
    t: i64,
}

/// Every death of the match, in order. `fights` and `lurks` are empty without walls.
pub fn build(
    input: &Inputs,
    watch: Option<&Watch>,
    utility: &Value,
    stories: &[Story],
    fights: &[Fight],
    lurks: &[Lurk],
) -> Vec<Value> {
    let kit = Kit::new(input);
    let mut rows = Vec::new();
    for story in stories {
        for moment in story.moments.iter().filter(|m| m.is_death()) {
            let Some(me) = moment.victim else { continue };
            let death = Death {
                input,
                kit: &kit,
                story,
                moment,
                me,
                t: moment.t,
            };
            let fight = fights.iter().find(|f| {
                f.died && f.player == me && Some(f.opponent) == moment.player && f.end == moment.t
            });
            let mut row = death.base(utility, fight);
            if let Some(watch) = watch {
                row["lurking"] = json!(lurks.iter().any(|l| l.covers(me, moment.t)));
                row["found"] = death.found(watch);
                if let Some(fight) = fight {
                    let seen = death.sighting(watch, fight);
                    row["fight"] = seen;
                    row["fight"]["again"] = again(watch, utility, fights, fight);
                }
            }
            rows.push(row);
        }
    }
    rows
}

impl Death<'_> {
    fn base(&self, utility: &Value, fight: Option<&Fight>) -> Value {
        let Self {
            input,
            kit,
            story,
            moment,
            me,
            t,
        } = *self;
        let killer = moment.player;
        let kill = input
            .kills
            .iter()
            .find(|k| k.t == t && k.victim == Some(me));
        let blow = kill.and_then(|k| killing_blow(k, input.damage));
        // The first hit of the fight that ended it. One shot is both.
        let hit = fight.map_or(blow.map_or(t, |d| d.t), |f| f.hit);
        let from = fight.map_or(hit, |f| f.first.seen);
        // Hands are empty from the moment of death, which can come just before the hit that did it.
        let ready = kit.gun(me, hit.min(t) - 1);
        let blinded = |id: Id, from: i64, to: i64| {
            list(&utility["blinds"]).iter().any(|b| {
                b["player_id"] == pid(id)
                    && integer(&b["start_ms"]).is_some_and(|start| start <= to)
                    && integer(&b["end_ms"]).is_some_and(|end| end >= from)
            })
        };
        let kill = story.moments.iter().rfind(|m| {
            m.kind == Kind::Kill && m.player == Some(me) && m.t < t && t - m.t <= KILL_MS
        });
        let own = kill.map(|m| {
            let track = &input.tracks[&me];
            let moved = units(position(track, m.t), position(track, t));
            json!({"ago_s": seconds(t - m.t), "moved_m": round(moved / 100.0, 1),
                "victim_id": m.victim.map(pid)})
        });
        let avenging = story.moments.iter().rfind(|m| {
            m.kind == Kind::Kill
                && m.player == killer
                && m.t < from
                && from - m.t <= KILL_MS
                && m.victim
                    .is_some_and(|v| v != me && team(input, v) == team(input, me))
        });
        // The first shot at anyone in the fight.
        let first_shot = input
            .shots
            .iter()
            .find(|s| s.shooter == Some(me) && s.t >= from && s.t <= t)
            .map(|s| {
                let speed = input.tracks.get(&me).and_then(|track| speed(track, s.t));
                json!({"t_ms": s.t, "weapon": gun(&s.e["weapon"]), "speed_mps": speed.map(|v| round(v, 2))})
            });
        json!({
            "round": story.number, "t_ms": t, "player_id": pid(me), "killer_id": killer.map(pid),
            "duel_id": duel_id(fight.and_then(|f| f.duel)),
            "weapon": blow.and_then(|d| gun(&d.weapon)), "wallbang": moment.wallbang,
            "hit_ms": hit, "flashed": blinded(me, from, hit),
            "enemy_blinded": killer.map(|id| blinded(id, from, t)),
            "gun": ready, "item": kit.at(me, ITEM, hit.min(t) - 1), "first_shot": first_shot,
            "own_kill": own, "mate_killed_ago_s": avenging.map(|m| seconds(from - m.t)),
            "mates_alive": crate::habits::alive_before(story, t).into_iter()
                .filter(|&id| id != me && team(input, id) == team(input, me)).count(),
            "charges": kit.charges(me, from),
            "lurking": null, "found": null, "fight": null,
        })
    }

    /// The living enemies the player had on their own screen right before dying, and whether that told
    /// the team where they were: teammates see them on the minimap.
    fn found(&self, watch: &Watch) -> Value {
        let Self {
            input,
            story,
            me,
            t,
            ..
        } = *self;
        let here = position(&input.tracks[&me], t);
        let mut found = Vec::new();
        for foe in crate::habits::alive_before(story, t) {
            if team(input, foe) == team(input, me) {
                continue;
            }
            let Some(last) = back(t, FOUND_MS, story).find(|&at| watches(watch, me, foe, at))
            else {
                continue;
            };
            let first = back(t, FOUND_MS, story)
                .filter(|&at| watches(watch, me, foe, at))
                .min()
                .unwrap_or(last);
            // Iso's ultimate puts two players in an arena far outside the map, which gives nothing away.
            let known = back(first, crate::watch::RECENT_MS, story).any(|at| {
                units(position(&input.tracks[&foe], at), here) <= OFF_MAP
                    && watch
                        .mates(story, me, at)
                        .iter()
                        .any(|&id| watches(watch, id, foe, at))
            });
            let at = place(position(&input.tracks[&foe], last));
            found.push(json!({"player_id": pid(foe), "at": at, "new": !known}));
        }
        json!(found)
    }

    fn sighting(&self, watch: &Watch, fight: &Fight) -> Value {
        let Self {
            input, story, me, ..
        } = *self;
        let foe = fight.opponent;
        let first = &fight.first;
        let seen = first.seen;
        let mates = watch.mates(story, me, seen);
        let screen = |by: &[Id]| {
            back(seen - STEP_IN_MS, SEEN_MS, story)
                .find(|&t| by.iter().any(|&id| watches(watch, id, foe, t)))
        };
        let own = screen(&[me]);
        // Peeking the same angle again: both close to where they were.
        let same = |t: i64| {
            let was = |id: Id| input.stances.head(&input.tracks[&id], t);
            units(was(me), first.eye.at) <= SAME_PLACE && units(was(foe), first.spot) <= SAME_PLACE
        };
        // How long before the team last had an enemy on a screen, which puts them on the minimap.
        let known = |foe: Id| {
            let team_saw = back(seen, SEEN_MS, story)
                .find(|&t| mates.iter().any(|&id| watches(watch, id, foe, t)));
            team_saw.map(|t| seconds(seen - t))
        };
        // Where the player or the team last had an enemy on screen, in time to do something about it.
        let last_seen = |foe: Id| {
            let from = seen - ACT_MS;
            let found = back(from, SIDES_MS, story).find(|&t| {
                let mut eyes = watch.mates(story, me, t);
                eyes.push(me);
                eyes.iter().any(|&id| watches(watch, id, foe, t))
            });
            found.map(|t| {
                // Where they then came out in front of the player.
                let grid =
                    (t.div_euclid(STEP_MS)..=fight.end.div_euclid(STEP_MS)).map(|i| i * STEP_MS);
                let mut heads = grid.filter_map(|t| Some((t, head_of(input, foe, t)?)));
                let out = heads.find(|&(_, head)| watch.walls.clear(first.eye.at, head));
                let at = |t: i64| place(position(&input.tracks[&foe], t));
                json!({"ago_s": seconds(seen - t), "at": at(t), "out": out.map(|(t, _)| at(t))})
            })
        };
        let (trade, walk) = self.help(watch, &mates, seen, first.spot);
        let map = text(&input.parsed.manifest["map"]).unwrap_or_default();
        let spot = guides::held(map, position(&input.tracks[&foe], seen));
        let ears = heard_steps(input, foe, me, (seen - HEARD_MS).max(story.live), seen);
        json!({
            "seen_ms": seen, "stepped": first.stepped, "came": first.came,
            "off_deg": round(first.off, 1),
            "you_at": place(first.eye.at), "enemy_at": place(first.spot),
            "own_saw_s": own.map(|t| seconds(seen - t)), "same_angle": own.map(same),
            "team_saw_s": known(foe), "last_seen": last_seen(foe),
            "sniper_known": self.sniper(watch, fight),
            "heard_s": seconds(ears),
            "trade_s": trade, "mate_walk_s": walk.map(|(s, _)| s),
            "mate_id": walk.map(|(_, id)| pid(id)),
            "others_watching": watchers(watch, fight).iter().map(|&(ms, id)|
                json!({"player_id": pid(id), "ms": ms, "last_seen": last_seen(id)})
            ).collect::<Vec<_>>(),
            "mates": mates.iter().map(|&id| json!({"player_id": pid(id),
                "charges": self.kit.charges(id, seen)})).collect::<Vec<_>>(),
            "cover_s": self.cover(watch, fight),
            "double": self.double(watch, fight),
            "peek": peek(watch.walls, first.eye.at, first.spot),
            "enemy_reloading": self.kit.gun(foe, seen) == Some("reloading"),
            "spot": spot.map(|(name, common, far)|
                json!({"name": name, "common": common, "m": round(far / 100.0, 1)})),
        })
    }

    /// How soon a teammate could have shot at the killer, and how soon one could have been here.
    fn help(
        &self,
        watch: &Watch,
        mates: &[Id],
        t: i64,
        killer: Point,
    ) -> (Option<f64>, Option<(f64, Id)>) {
        let limit = TRADE_LIMIT_S * RUN;
        let here = watch.place(self.me, t);
        let mut trade = f64::INFINITY;
        let mut walk: Option<(f64, Id)> = None;
        for &mate in mates {
            let reach = watch.ground.within(watch.place(mate, t), f64::INFINITY);
            if watch
                .eye(mate, t)
                .is_some_and(|eye| watch.walls.clear(eye.at, killer))
            {
                trade = 0.0;
            }
            // No way at all is a hole in the map's mesh, not a wall, and from above a teammate can drop
            // further than the walk allows. Then the straight line stands in.
            let straight = here.and_then(|here| {
                let (from, to) = (watch.eye(mate, t)?.at, watch.eye(self.me, t)?.at);
                (!reach.contains_key(&here) || from.z - to.z > DROP).then(|| units(from, to))
            });
            trade = straight
                .filter(|&far| far <= limit)
                .map_or(trade, |far| trade.min(far));
            let mut near: Vec<_> = reach
                .iter()
                .filter(|(_, &far)| far < trade && far <= limit)
                .collect();
            near.sort_by(|a, b| a.1.total_cmp(b.1));
            let view = near.into_iter().find(|(&i, _)| {
                let head = raised(watch.ground.places[i].at, HEAD);
                watch.walls.clear(head, killer)
            });
            trade = view.map_or(trade, |(_, &far)| far);
            let far = straight.or(here.and_then(|here| reach.get(&here)).copied());
            if let Some(far) = far.filter(|&far| far <= limit) {
                if walk.is_none_or(|(best, _)| far < best) {
                    walk = Some((far, mate));
                }
            }
        }
        let trade = trade.is_finite().then(|| round(trade / RUN, 2));
        (trade, walk.map(|(far, id)| (round(far / RUN, 2), id)))
    }

    /// Whether the killer's sniper had been seen or fired from this angle earlier in the round.
    fn sniper(&self, watch: &Watch, fight: &Fight) -> bool {
        let Self {
            input, story, me, ..
        } = *self;
        let foe = fight.opponent;
        let sniper = text(&self.moment.weapon).is_some_and(|gun| SNIPERS.contains(&gun));
        let until = fight.first.seen - EARLIER_MS;
        let there = |t: i64| {
            let track = &input.tracks[&foe];
            units(input.stances.head(track, t), fight.first.spot) <= SAME_PLACE
        };
        let fired = input.shots.iter().any(|s| {
            s.shooter == Some(foe)
                && s.t > story.live
                && s.t < until
                && gun(&s.e["weapon"]).is_some_and(|gun| SNIPERS.contains(&gun))
                && there(s.t)
        });
        sniper
            && (fired
                || back(until, until - story.live, story).any(|t| {
                    let mut eyes = watch.mates(story, me, t);
                    eyes.push(me);
                    there(t) && eyes.iter().any(|&id| watches(watch, id, foe, t))
                }))
    }

    /// The moment two enemies first had the player on screen at once: how long before the first hit
    /// that was, and how long a run to the closest place none of the enemies watching could see.
    /// Null when it never happened, and `cover_s` when there was no such place near by.
    fn double(&self, watch: &Watch, fight: &Fight) -> Value {
        let foes: Vec<Id> = std::iter::once(fight.opponent)
            .chain(watchers(watch, fight).into_iter().map(|(_, id)| id))
            .collect();
        let looking = |t: i64| {
            foes.iter()
                .filter(|&&id| watches(watch, id, self.me, t))
                .count()
        };
        let grid = (fight.first.seen.div_euclid(DOUBLE_STEP_MS)
            ..=fight.end.div_euclid(DOUBLE_STEP_MS))
            .map(|i| (i * DOUBLE_STEP_MS).max(fight.first.seen));
        let Some(t) = grid.into_iter().find(|&t| looking(t) >= 2) else {
            return Value::Null;
        };
        let heads: Vec<_> = foes
            .iter()
            .filter_map(|&id| head_of(self.input, id, t))
            .collect();
        let hidden = |at: Point| heads.iter().all(|&head| !watch.walls.clear(at, head));
        let near = watch.ground.within(watch.place(self.me, t), NEAR_COVER);
        let walked = near
            .iter()
            .map(|(&i, &far)| (far, raised(watch.ground.places[i].at, HEAD)))
            .filter(|&(_, at)| hidden(at));
        // Places are a step apart, so the player's own way there finds cover that is closer.
        let track = &self.input.tracks[&self.me];
        let stood = watch.eye(self.me, t).map(|eye| eye.at);
        let came = ((t - COVER_MS).div_euclid(COVER_STEP_MS)..t.div_euclid(COVER_STEP_MS))
            .map(|i| i * COVER_STEP_MS)
            .filter(|&t| nearest(track, t).is_some())
            .filter_map(|t| Some(watch.eye(self.me, t)?.at))
            .filter(|&at| hidden(at))
            .filter_map(|at| Some((units(at, stood?), at)))
            .filter(|&(far, _)| far <= NEAR_COVER);
        let cover = walked.chain(came).min_by(|a, b| a.0.total_cmp(&b.0));
        json!({
            "before_hit_s": seconds((fight.hit.min(fight.end) - t).max(0)),
            "cover_s": cover.map(|(far, _)| round(far / RUN, 2)),
            "cover_at": cover.map(|(_, at)| place(at)),
        })
    }

    /// How long a run it was, when the first hit landed, back to the closest place on the player's own
    /// way there that the killer couldn't see.
    fn cover(&self, watch: &Watch, fight: &Fight) -> Option<f64> {
        let track = self.input.tracks.get(&self.me)?;
        let hit = fight.hit.min(fight.end);
        let stood = watch.eye(self.me, hit)?.at;
        let killer = head_of(self.input, fight.opponent, hit)?;
        let from = fight.first.seen - COVER_MS;
        let grid = (from.div_euclid(COVER_STEP_MS)..=hit.div_euclid(COVER_STEP_MS))
            .map(|i| i * COVER_STEP_MS);
        let hidden = grid
            .filter(|&t| nearest(track, t).is_some())
            .filter_map(|t| Some(watch.eye(self.me, t)?.at))
            .filter(|&eye| !watch.walls.clear(eye, killer))
            .map(|eye| units(stood, eye));
        let far = hidden.min_by(f64::total_cmp)?;
        Some(round(far / RUN, 2))
    }
}

/// A sidestep around the corner the player met the enemy at: from where the enemy can't see them to
/// where they have the enemy's head and chest in view, both at eye height. `edge` is the last place
/// between the two where the enemy still can't see them. Null when there's no such
/// corner beside them.
fn peek(walls: &Walls, eye: Point, enemy: Point) -> Value {
    let (dx, dy) = (enemy.x - eye.x, enemy.y - eye.y);
    let far = dx.hypot(dy);
    if far < PEEK_FROM {
        return Value::Null;
    }
    let beside = |by: f64| Point {
        x: eye.x - dy / far * by,
        y: eye.y + dx / far * by,
        ..eye
    };
    // Nothing between here and there, and the same floor under it.
    let walkable = |to: Point| {
        let floor = walls.first_hit(to, raised(to, -HEAD - LEDGE));
        walls.clear(eye, to)
            && walls.clear(raised(eye, -KNEE), raised(to, -KNEE))
            && floor.is_some_and(|floor| to.z - floor.z > KNEE)
    };
    let open = |at: Point| walls.clear(at, enemy) && walls.clear(at, raised(enemy, -CHEST));
    let steps = |by: f64, most: f64| {
        let count = (most / PEEK_STEP) as i32;
        let along =
            (0..=count).map(move |i| beside(by.signum() * (by.abs() + f64::from(i) * PEEK_STEP)));
        along.take_while(|&at| walkable(at))
    };
    let ways = [1.0, -1.0].into_iter().filter_map(|side| {
        let hidden = steps(side * PEEK_STEP, PEEK_MOST).find(|&at| !walls.clear(at, enemy))?;
        // Back from the corner for a run-up, and out of it far enough to see all of them.
        let back = steps(side * units(eye, hidden), PEEK_RUN_UP);
        let from = back.take_while(|&at| !walls.clear(at, enemy)).last()?;
        let seen = std::iter::once(eye)
            .chain(steps(-side * PEEK_STEP, PEEK_OUT))
            .find(|&at| open(at))?;
        let out = steps(-side * units(eye, seen).max(1.0), PEEK_CLEAR);
        let to = out.take_while(|&at| open(at)).last().unwrap_or(seen);
        Some((from, hidden, to))
    });
    let shortest = ways.min_by(|a, b| units(a.0, a.2).total_cmp(&units(b.0, b.2)));
    shortest.map_or(
        Value::Null,
        |(from, edge, to)| json!({"from": place(from), "edge": place(edge), "to": place(to)}),
    )
}

/// An earlier round's fight from the same spot, facing the same way on the same side, when the
/// enemy answered it this time with an ability or with two players.
fn again(watch: &Watch, utility: &Value, fights: &[Fight], fight: &Fight) -> Value {
    let input = watch.input;
    let (me, story, seen) = (fight.player, fight.story, fight.first.seen);
    let Some(track) = input.tracks.get(&me) else {
        return Value::Null;
    };
    let here = position(track, seen);
    let from = seen - HELD_MS;
    let held = from > story.live
        && back(seen, HELD_MS, story).all(|t| units(position(track, t), here) <= HELD);
    let side = |story: &Story| story.sides.get(team(input, me)).cloned();
    let before = fights.iter().rfind(|f| {
        if f.story.number >= story.number || side(f.story) != side(story) {
            return false;
        }
        let t = if f.player == me {
            f.first.seen
        } else if f.opponent == me {
            f.hit
        } else {
            return false;
        };
        nearest(track, t).is_some_and(|s| {
            let turn = (s.yaw - fight.first.eye.yaw + 180.0).rem_euclid(360.0) - 180.0;
            units(s.position, here) <= SAME_PLACE && turn.abs() <= SAME_WAY
        })
    });
    let Some(before) = before.filter(|_| held) else {
        return Value::Null;
    };
    let enemy = |id: &Value| {
        let known = input.players.by_id.keys().find(|&&other| *id == pid(other));
        known.is_some_and(|&other| team(input, other) != team(input, me))
    };
    let ability = list(&utility["items"]).iter().find(|item| {
        let start = integer(&item["start_ms"]);
        enemy(&item["player_id"])
            && start.is_some_and(|start| start >= from && start <= fight.end)
            && Point::from_json(&item["at"])
                .is_some_and(|at| (at.x - here.x).hypot(at.y - here.y) <= CLEARED)
    });
    let second = watchers(watch, fight).first().map(|&(_, id)| pid(id));
    if ability.is_none() && second.is_none() {
        return Value::Null;
    }
    json!({"round": before.story.number, "ability": ability.map(|item| &item["ability"]),
        "second_id": second})
}
