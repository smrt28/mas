//! Local imperfect-information player. Strategy consumes only the shared filtered view.
mod runner;
pub use runner::{BotConfig, run};

use crate::{Action, CELLS, COLS, Phase, Piece, Rank, View, blocked, combat, home, visibility};
use rand::{
    Rng, SeedableRng,
    rngs::StdRng,
    seq::{IndexedRandom, SliceRandom},
};
use std::collections::VecDeque;

const ALL: u16 = (1 << 11) - 1;
const MOBILE: u16 = (1 << 9) - 1;
fn bit(rank: Rank) -> u16 {
    1 << rank as usize
}
fn value(rank: Rank) -> f64 {
    [
        180., 140., 100., 75., 55., 40., 30., 65., 70., 45., 100_000.,
    ][rank as usize]
}

type Board = Vec<Option<Piece>>;

pub struct Bot {
    level: u8,
    rng: StdRng,
    previous: Option<View>,
    // Possible ranks follow a piece as it moves; empty cells carry no information.
    masks: [u16; CELLS],
    visits: [u16; CELLS],
    recent: VecDeque<(usize, usize)>,
    deployment: Option<Vec<(usize, Rank)>>,
}
impl Bot {
    pub fn new(level: u8, seed: u64) -> Result<Self, &'static str> {
        if !(1..=9).contains(&level) {
            return Err("Difficulty must be an integer from 1 to 9");
        }
        Ok(Self {
            level,
            rng: StdRng::seed_from_u64(seed),
            previous: None,
            masks: [ALL; CELLS],
            visits: [0; CELLS],
            recent: VecDeque::new(),
            deployment: None,
        })
    }

    pub fn observe(&mut self, raw: &View) -> Result<(), &'static str> {
        let view = visibility::filtered_view(raw)?;
        let changed = self.previous.as_ref().is_none_or(|old| old.ply != view.ply);
        if changed {
            if let Some(old) = &self.previous {
                if view.ply == old.ply + 1 {
                    if let Some(m) = &view.motion
                        && m.ply == view.ply
                    {
                        if m.piece.owner != view.you {
                            let mut mask = self.masks[m.from] & MOBILE;
                            let dx = (m.from % COLS).abs_diff(m.to % COLS);
                            let dy = (m.from / COLS).abs_diff(m.to / COLS);
                            if dx > 1 || dy > 1 {
                                mask &= bit(Rank::Scout);
                            }
                            // A surviving enemy attacker stays secret, but combat gives constraints.
                            if let Some(defender) = &m.defender
                                && let Some(rank) = defender.rank
                            {
                                mask &= Rank::ALL
                                    .into_iter()
                                    .filter(|r| {
                                        let result = combat(*r, rank);
                                        (result <= 0) == m.piece_lost
                                            && (result >= 0) == m.defender_lost
                                    })
                                    .fold(0, |bits, r| bits | bit(r));
                            }
                            self.masks[m.from] = ALL;
                            self.masks[m.to] = if mask == 0 { MOBILE } else { mask };
                        } else {
                            self.recent.push_back((m.from, m.to));
                            if self.recent.len() > 12 {
                                self.recent.pop_front();
                            }
                            self.visits[m.to] = self.visits[m.to].saturating_add(1);
                            // Only learn the defender during an animation the GUI would show.
                            if visibility::new_visible_motion(Some(old), &view)
                                && !m.defender_lost
                                && let Some(rank) = m.defender.as_ref().and_then(|p| p.rank)
                            {
                                self.masks[m.to] = bit(rank);
                            }
                        }
                    }
                } else {
                    // Missing moves cannot safely identify which hidden piece moved where.
                    self.masks.fill(ALL);
                }
            }
            for (at, cell) in view.board.iter().enumerate() {
                if cell.as_ref().is_none_or(|p| p.owner == view.you) {
                    self.masks[at] = ALL;
                }
            }
        }
        self.previous = Some(view);
        Ok(())
    }

    /// One action per acknowledged state. Waiting, locked setup and opponent turns yield None.
    pub fn action(&mut self, elapsed_ms: u64) -> Option<Action> {
        let view = self.previous.clone()?;
        if view.can_claim_victory() {
            return Some(Action::ClaimVictory { turn_id: view.ply });
        }
        match view.phase {
            Phase::Placement if !view.ready[view.you] => {
                if self.deployment.is_none() {
                    self.deployment = Some(self.layout(view.you));
                }
                // Preserve any server autofill/acknowledged placement.
                let remaining = &view.reserve;
                let choice = self
                    .deployment
                    .as_ref()?
                    .iter()
                    .find(|(at, rank)| {
                        view.board[*at].is_none()
                            && remaining.iter().any(|(r, n)| r == rank && *n > 0)
                    })
                    .copied()
                    .or_else(|| {
                        let at = (0..CELLS)
                            .find(|at| home(view.you, *at) && view.board[*at].is_none())?;
                        let rank = remaining.iter().find(|(_, n)| *n > 0)?.0;
                        Some((at, rank))
                    });
                Some(match choice {
                    Some((at, rank)) => Action::Place { at, rank },
                    None => Action::Ready,
                })
            }
            Phase::Playing if view.turn == view.you => {
                if view.motion.as_ref().is_some_and(|m| {
                    m.elapsed_ms.saturating_add(elapsed_ms)
                        < visibility::motion_duration_ms(m.defender.is_some())
                }) {
                    return None;
                }
                self.choose_move(&view)
            }
            _ => None,
        }
    }

    fn layout(&mut self, owner: usize) -> Vec<(usize, Rank)> {
        // Work in local coordinates: row zero is the safe back rank.
        let mut cells = [None; 40];
        if self.level >= 3 {
            let flag_x = *[1, 2, 7, 8].choose(&mut self.rng).unwrap();
            cells[flag_x] = Some(Rank::Flag);
            for at in [flag_x - 1, flag_x + 1, flag_x + COLS] {
                cells[at] = Some(Rank::Mine);
            }
            let mut sites: Vec<_> = (0..20).filter(|at| cells[*at].is_none()).collect();
            sites.shuffle(&mut self.rng);
            for at in sites.into_iter().take(5) {
                cells[at] = Some(Rank::Mine);
            }
            // Attackers and reconnaissance at the front; miners have several exit lanes.
            for (at, rank) in [
                (30, Rank::Scout),
                (34, Rank::Scout),
                (39, Rank::Scout),
                (31, Rank::Captain),
                (35, Rank::General),
                (38, Rank::Cadet),
                (20, Rank::Miner),
                (24, Rank::Miner),
                (29, Rank::Miner),
            ] {
                cells[at] = Some(rank);
            }
        }
        let mut ranks = Vec::new();
        for rank in Rank::ALL {
            let used = cells.iter().filter(|r| **r == Some(rank)).count();
            ranks.extend(std::iter::repeat_n(rank, rank.count() - used));
        }
        ranks.shuffle(&mut self.rng);
        cells
            .into_iter()
            .enumerate()
            .map(|(at, rank)| {
                let x = at % COLS;
                let y = at / COLS;
                let square = if owner == 0 {
                    (10 - y) * COLS + x
                } else {
                    y * COLS + (9 - x)
                };
                (square, rank.unwrap_or_else(|| ranks.pop().unwrap()))
            })
            .collect()
    }

    fn probabilities(&self, view: &View) -> [[f64; 11]; CELLS] {
        let mut available = [0.; 11];
        for rank in Rank::ALL {
            available[rank as usize] = view.remaining(1 - view.you, rank) as f64;
        }
        for (at, cell) in view.board.iter().enumerate() {
            if cell.as_ref().is_some_and(|p| p.owner != view.you)
                && self.masks[at].count_ones() == 1
            {
                let r = self.masks[at].trailing_zeros() as usize;
                available[r] = (available[r] - 1.).max(0.);
            }
        }
        let mut probs = [[0.; 11]; CELLS];
        for (at, cell) in view.board.iter().enumerate() {
            if cell.as_ref().is_none_or(|p| p.owner == view.you) {
                continue;
            }
            let mask = if self.level >= 3 { self.masks[at] } else { ALL };
            for rank in Rank::ALL {
                if mask & bit(rank) == 0 {
                    continue;
                }
                let singleton = mask.count_ones() == 1;
                let mut weight = if singleton {
                    1.
                } else {
                    available[rank as usize]
                };
                if self.level >= 5 && !singleton && matches!(rank, Rank::Flag | Rank::Mine) {
                    // Soft deployment prior, never certainty: rear pieces are likelier objectives.
                    let depth = if view.you == 0 {
                        at / COLS
                    } else {
                        10 - at / COLS
                    };
                    weight *= if depth == 0 {
                        2.5
                    } else if depth >= 3 {
                        0.5
                    } else {
                        1.
                    };
                }
                probs[at][rank as usize] = weight;
            }
            let sum: f64 = probs[at].iter().sum();
            if sum > 0. {
                for p in &mut probs[at] {
                    *p /= sum;
                }
            } else {
                for rank in Rank::ALL {
                    probs[at][rank as usize] = if mask & bit(rank) != 0 {
                        1. / mask.count_ones() as f64
                    } else {
                        0.
                    };
                }
            }
        }
        probs
    }

    fn choose_move(&mut self, view: &View) -> Option<Action> {
        let board: Board = view
            .board
            .iter()
            .map(|p| {
                p.as_ref().map(|p| Piece {
                    owner: p.owner,
                    rank: p.rank.unwrap_or(Rank::Rifleman),
                })
            })
            .collect();
        let probs = self.probabilities(view);
        let distances = self.goal_distances(view, &probs);
        let mut choices = Vec::new();
        for (from, piece) in board.iter().enumerate() {
            if piece.is_none_or(|p| p.owner != view.you || !p.rank.mobile()) {
                continue;
            }
            for to in view.legal_targets(from) {
                choices.push((from, to));
            }
        }
        if self.level == 1 {
            return choices
                .choose(&mut self.rng)
                .map(|&(from, to)| Action::Move { from, to });
        }
        let mut best = None;
        let mut best_score = f64::NEG_INFINITY;
        for (from, to) in choices {
            let rank = board[from].unwrap().rank;
            let mut win = 1.;
            let mut gain = 0.;
            if board[to].is_some() {
                win = 0.;
                for enemy in Rank::ALL {
                    let p = probs[to][enemy as usize];
                    let outcome = combat(rank, enemy);
                    if outcome >= 0 {
                        gain += p * value(enemy);
                    }
                    if outcome <= 0 {
                        gain -= p * value(rank);
                    }
                    if outcome > 0 {
                        win += p;
                    }
                }
                // Revealing an unknown piece is useful, especially with expendable scouts.
                let uncertainty = 1. - probs[to].iter().copied().fold(0., f64::max);
                gain += uncertainty * (10. - value(rank) * 0.02);
            }
            let mut next = board.clone();
            next[from] = None;
            next[to] = Some(Piece {
                owner: view.you,
                rank,
            });
            let progress = distances[rank as usize][from] - distances[rank as usize][to];
            let mut score = gain + win * progress * (1.5 + self.level as f64 * 0.5);
            if self.level >= 3 {
                // Expected loss of the moved piece to the opponent's best immediate attack.
                let risk = self.threat(&next, &probs, view.you, to);
                score -= win * risk * (0.35 + self.level as f64 * 0.08);
            }
            if self.level >= 6 {
                // Also examine discovered attacks and flag threats after vacating the origin.
                let worst = (0..CELLS)
                    .filter(|at| *at != to && next[*at].is_some_and(|p| p.owner == view.you))
                    .map(|at| self.threat(&next, &probs, view.you, at))
                    .fold(0., f64::max);
                score -= worst * 0.85;
            }
            if self.level >= 4 {
                score -= self.visits[to] as f64 * 1.5;
                score -= self
                    .recent
                    .iter()
                    .filter(|&&(a, b)| (a == to && b == from) || (a == from && b == to))
                    .count() as f64
                    * 12.;
            }
            let noise = (9 - self.level) as f64;
            score += self.rng.random_range(-1.0..1.0) * noise * noise * 1.5;
            if score > best_score {
                best_score = score;
                best = Some(Action::Move { from, to });
            }
        }
        best
    }

    fn threat(&self, board: &Board, probs: &[[f64; 11]; CELLS], you: usize, target: usize) -> f64 {
        let defender = board[target].unwrap().rank;
        let mut worst: f64 = 0.;
        // An attack is orthogonal; only the first occupied square in a ray can attack.
        for (dx, dy) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
            let (mut x, mut y) = ((target % COLS) as i32 + dx, (target / COLS) as i32 + dy);
            let mut distance = 1;
            while (0..10).contains(&x) && (0..11).contains(&y) {
                let at = (y * 10 + x) as usize;
                if blocked(at) {
                    break;
                }
                if let Some(attacker) = board[at] {
                    if attacker.owner != you {
                        let mut expected = 0.;
                        for rank in Rank::ALL {
                            if !rank.mobile() || (distance > 1 && rank != Rank::Scout) {
                                continue;
                            }
                            let result = combat(rank, defender);
                            let gain = if result >= 0 { value(defender) } else { 0. }
                                - if result <= 0 { value(rank) * 0.6 } else { 0. };
                            expected += probs[at][rank as usize] * gain;
                        }
                        worst = worst.max(expected);
                    }
                    break;
                }
                x += dx;
                y += dy;
                distance += 1;
            }
        }
        worst
    }

    fn goal_distances(&self, view: &View, probs: &[[f64; 11]; CELLS]) -> [[f64; CELLS]; 11] {
        let mut result = [[40.; CELLS]; 11];
        for rank in Rank::ALL.into_iter().filter(|r| r.mobile()) {
            let distances = &mut result[rank as usize];
            let mut queue = VecDeque::new();
            for (at, piece) in view.board.iter().enumerate() {
                if piece.as_ref().is_some_and(|p| p.owner != view.you) {
                    let mut reward = 0.;
                    for enemy in Rank::ALL {
                        let outcome = combat(rank, enemy);
                        // Goal selection emphasizes approachable targets and flags, not certain suicides.
                        reward += probs[at][enemy as usize]
                            * if enemy == Rank::Flag {
                                200.
                            } else if outcome >= 0 {
                                15.
                            } else {
                                -10.
                            };
                    }
                    distances[at] = 12. - reward.clamp(-10., 100.) * 0.1;
                    queue.push_back(at);
                }
            }
            // Small weighted multi-source shortest paths, respecting lakes and friendly immobiles.
            while let Some(at) = queue.pop_front() {
                for dy in -1..=1 {
                    for dx in -1..=1 {
                        if dx == 0 && dy == 0 {
                            continue;
                        }
                        let (x, y) = ((at % COLS) as i32 + dx, (at / COLS) as i32 + dy);
                        if !(0..10).contains(&x) || !(0..11).contains(&y) {
                            continue;
                        }
                        let next = (y * 10 + x) as usize;
                        if blocked(next) {
                            continue;
                        }
                        if view.board[next].as_ref().is_some_and(|p| {
                            p.owner == view.you && p.rank.is_some_and(|r| !r.mobile())
                        }) {
                            continue;
                        }
                        // Enemy cells are targets, not corridors through occupied squares.
                        if view.board[next]
                            .as_ref()
                            .is_some_and(|p| p.owner != view.you)
                        {
                            continue;
                        }
                        if view.board[at].as_ref().is_some_and(|p| p.owner != view.you)
                            && dx != 0
                            && dy != 0
                        {
                            continue;
                        }
                        let cost = if view.board[next].is_some() { 1.5 } else { 1. };
                        if distances[next] > distances[at] + cost {
                            distances[next] = distances[at] + cost;
                            queue.push_back(next);
                        }
                    }
                }
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Config, Game};

    fn position(pieces: &[(usize, usize, Rank)]) -> Game {
        let mut game = Game::new(0, &Config::default());
        game.phase = Phase::Playing;
        game.turn = 0;
        for &(at, owner, rank) in pieces {
            game.board[at] = Some(Piece { owner, rank });
        }
        game
    }
    fn informed(game: &Game) -> Bot {
        let mut bot = Bot::new(9, 42).unwrap();
        bot.observe(&game.view(0, "test", 0)).unwrap();
        for (at, piece) in game.board.iter().enumerate() {
            if let Some(p) = piece
                && p.owner == 1
            {
                bot.masks[at] = bit(p.rank);
            }
        }
        bot
    }
    #[test]
    fn tactical_specialists_and_flag_defense() {
        for (game, expected) in [
            (
                position(&[
                    (55, 0, Rank::Miner),
                    (54, 1, Rank::Mine),
                    (65, 0, Rank::Marshal),
                ]),
                Action::Move { from: 55, to: 54 },
            ),
            (
                position(&[
                    (55, 0, Rank::Marshal),
                    (54, 1, Rank::Spy),
                    (64, 0, Rank::Captain),
                ]),
                Action::Move { from: 64, to: 54 },
            ),
            (
                position(&[
                    (99, 0, Rank::Flag),
                    (89, 1, Rank::Scout),
                    (88, 0, Rank::Captain),
                    (55, 0, Rank::Marshal),
                ]),
                Action::Move { from: 88, to: 89 },
            ),
            (
                position(&[
                    (55, 0, Rank::Scout),
                    (54, 1, Rank::Flag),
                    (65, 0, Rank::Marshal),
                ]),
                Action::Move { from: 55, to: 54 },
            ),
        ] {
            assert_eq!(informed(&game).action(1000), Some(expected));
        }
    }
    #[test]
    fn memory_tracks_scouts_and_infers_surviving_attackers_without_revealing_them() {
        let cfg = Config::default();
        let mut game = position(&[
            (0, 1, Rank::Scout),
            (109, 0, Rank::Flag),
            (70, 0, Rank::Miner),
            (9, 1, Rank::Flag),
        ]);
        game.turn = 1;
        let mut bot = Bot::new(9, 42).unwrap();
        bot.observe(&game.view(0, "test", 0)).unwrap();
        game.apply(1, Action::Move { from: 0, to: 30 }, 0, &cfg)
            .unwrap();
        bot.observe(&game.view(0, "test", 0)).unwrap();
        assert_eq!(bot.masks[30], bit(Rank::Scout));
        // A hidden surviving attacker beating a marshal must be the spy.
        let mut game = position(&[
            (55, 0, Rank::Marshal),
            (54, 1, Rank::Spy),
            (70, 0, Rank::Miner),
            (109, 0, Rank::Flag),
            (0, 1, Rank::Flag),
        ]);
        game.turn = 1;
        let mut bot = Bot::new(9, 42).unwrap();
        bot.observe(&game.view(0, "test", 0)).unwrap();
        game.apply(1, Action::Move { from: 54, to: 55 }, 0, &cfg)
            .unwrap();
        let view = game.view(0, "test", 0);
        assert_eq!(view.motion.as_ref().unwrap().piece.rank, None);
        bot.observe(&view).unwrap();
        assert_eq!(bot.masks[55], bit(Rank::Spy));
    }
    #[test]
    fn defender_reveals_are_learned_only_during_visible_combat() {
        let cfg = Config::default();
        let mut game = position(&[
            (55, 0, Rank::Scout),
            (54, 1, Rank::Mine),
            (109, 0, Rank::Flag),
            (0, 1, Rank::Flag),
            (1, 1, Rank::Scout),
        ]);
        let mut live = Bot::new(9, 42).unwrap();
        let mut late = Bot::new(9, 42).unwrap();
        live.observe(&game.view(0, "test", 0)).unwrap();
        late.observe(&game.view(0, "test", 0)).unwrap();
        game.apply(0, Action::Move { from: 55, to: 54 }, 0, &cfg)
            .unwrap();
        live.observe(&game.view(0, "test", 0)).unwrap();
        late.observe(&game.view(0, "test", 1000)).unwrap();
        assert_eq!(live.masks[54], bit(Rank::Mine));
        assert_eq!(late.masks[54], ALL);
    }
}
