use super::Bot;
use crate::{Action, Phase, Reply, View, connection};
use std::{
    net::{Shutdown, TcpStream},
    sync::mpsc::{self, SyncSender},
    time::{Duration, Instant},
};

#[derive(Debug)]
pub struct BotConfig {
    pub level: u8,
    pub server: String,
    pub game: String,
}
impl BotConfig {
    pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Self, &'static str> {
        let args: Vec<_> = args.into_iter().collect();
        if args.len() != 3 {
            return Err("Usage: mas-bot-client <level 1-9> <server[:port]> <game name>");
        }
        let level = args[0]
            .parse::<u8>()
            .ok()
            .filter(|n| (1..=9).contains(n))
            .ok_or("Difficulty must be an integer from 1 to 9")?;
        let server = args[1].trim();
        let game = args[2].trim();
        if server.is_empty() || game.is_empty() {
            return Err("Server address and game name must not be empty");
        }
        Ok(Self {
            level,
            server: connection::server_address(server),
            game: game.into(),
        })
    }
}
struct Socket(Option<TcpStream>);
impl Drop for Socket {
    fn drop(&mut self) {
        if let Some(s) = &self.0 {
            let _ = s.shutdown(Shutdown::Both);
        }
    }
}
fn acknowledged(action: &Action, ply: u32, view: &View) -> bool {
    match action {
        Action::Place { at, .. } => view.board[*at].is_some(),
        Action::Ready => view.ready[view.you],
        Action::Move { .. } => view.ply != ply,
        Action::ClaimVictory { .. } => matches!(view.phase, Phase::Finished { .. }),
        _ => true,
    }
}

pub fn run(config: BotConfig) -> Result<(), &'static str> {
    let mut bot = Bot::new(config.level, rand::random())?;
    let (events_tx, events_rx) = mpsc::sync_channel(64);
    connection::spawn(config.server, 1, events_tx);
    let mut socket = Socket(None);
    let mut actions: Option<SyncSender<Action>> = None;
    let mut pending: Option<(Action, u32, Instant)> = None;
    let mut latest: Option<View> = None;
    let mut received = Instant::now();
    let mut last_send = Instant::now();
    let mut creation_sent: Option<Instant> = None;
    let mut retry_at = Instant::now();
    let mut rejections = 0;
    loop {
        let first = match events_rx.recv_timeout(Duration::from_millis(20)) {
            Ok(event) => Some(event),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(_) => return Err("Game connection worker stopped"),
        };
        for (_, event) in first.into_iter().chain(events_rx.try_iter()) {
            match event {
                connection::Event::ConnectingSocket(s) => socket.0 = Some(s),
                connection::Event::Connected(tx, s) => {
                    socket.0 = Some(s);
                    tx.try_send(Action::CreateGame {
                        game: config.game.clone(),
                    })
                    .map_err(|_| "Cannot create game")?;
                    actions = Some(tx);
                    creation_sent = Some(Instant::now());
                    println!(
                        "Authenticated. Creating game at difficulty {}.",
                        config.level
                    );
                }
                connection::Event::Reply(Reply::State { view }) => {
                    bot.observe(&view)?;
                    if latest.is_none() {
                        println!("Game created. Waiting for an opponent.");
                    }
                    if matches!(view.phase, Phase::Placement)
                        && latest
                            .as_ref()
                            .is_none_or(|v| !matches!(v.phase, Phase::Placement))
                    {
                        println!("Opponent joined. Deploying army.");
                    }
                    if matches!(view.phase, Phase::Playing)
                        && latest
                            .as_ref()
                            .is_none_or(|v| !matches!(v.phase, Phase::Playing))
                    {
                        println!("Deployment complete. Playing.");
                    }
                    if let Phase::Finished { winner, .. } = view.phase {
                        println!(
                            "{}",
                            match winner {
                                Some(p) if p == view.you => "Bot wins!",
                                Some(_) => "Bot loses.",
                                None => "Game ended in a draw or was interrupted.",
                            }
                        );
                        return Ok(());
                    }
                    if pending
                        .as_ref()
                        .is_some_and(|(action, ply, _)| acknowledged(action, *ply, &view))
                    {
                        pending = None;
                        rejections = 0;
                    }
                    received = Instant::now();
                    latest = Some(view);
                }
                connection::Event::Reply(Reply::Games { .. }) => {}
                connection::Event::Reply(Reply::Error { .. }) => {
                    if latest.is_none() {
                        return Err(
                            "Server rejected game creation (the name may already be in use)",
                        );
                    }
                    // A legal move can beat a time claim to the server, or setup can expire
                    // while a placement is in flight. Let pushed state settle before retrying.
                    pending = None;
                    rejections += 1;
                    if rejections >= 3 {
                        return Err("Server repeatedly rejected the bot action");
                    }
                    retry_at = Instant::now() + Duration::from_millis(300);
                    eprintln!("Action rejected; waiting for updated game state.");
                }
                connection::Event::Failed(reason) => {
                    eprintln!("Game connection: {reason}");
                    return Err(if latest.is_none() {
                        "Game creation was not confirmed. Check the address, matching build key, and that mas-server is rebuilt and restarted."
                    } else {
                        "Game connection lost"
                    });
                }
            }
        }
        if latest.is_none()
            && creation_sent.is_some_and(|sent| sent.elapsed() > Duration::from_secs(10))
        {
            return Err("Server did not confirm game creation");
        }
        if pending
            .as_ref()
            .is_some_and(|(_, _, sent)| sent.elapsed() > Duration::from_secs(10))
        {
            return Err("Server did not acknowledge the bot action");
        }
        if pending.is_none()
            && Instant::now() >= retry_at
            && last_send.elapsed() >= Duration::from_millis(30)
            && let Some(action) = bot.action(received.elapsed().as_millis() as u64)
        {
            if let Action::Move { from, to } = action {
                println!(
                    "Move {}: {} → {}",
                    latest.as_ref().unwrap().ply + 1,
                    crate::square(from),
                    crate::square(to)
                );
            }
            actions
                .as_ref()
                .ok_or("Game is disconnected")?
                .try_send(action.clone())
                .map_err(|_| "Game connection busy or closed")?;
            last_send = Instant::now();
            pending = Some((action, latest.as_ref().unwrap().ply, last_send));
        }
    }
}
