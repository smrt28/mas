use marsal_a_spion::{
    bot::{Bot, BotConfig},
    *,
};

#[test]
fn command_line_validates_level_address_and_name() {
    for level in ["0", "10", "-1", "smart", ""] {
        assert!(BotConfig::parse([level.into(), "localhost".into(), "test".into()]).is_err());
    }
    for level in 1..=9 {
        let cfg =
            BotConfig::parse([level.to_string(), "::1".into(), "  my game  ".into()]).unwrap();
        assert_eq!(cfg.server, "[::1]:4000");
        assert_eq!(cfg.game, "my game");
    }
    assert!(BotConfig::parse(Vec::new()).is_err());
    assert!(BotConfig::parse(["9".into(), "".into(), "test".into()]).is_err());
}

fn deploy(game: &mut Game, bots: &mut [Bot; 2], cfg: &Config) {
    for (owner, bot) in bots.iter_mut().enumerate() {
        for _ in 0..41 {
            bot.observe(&game.view(owner, "test", 0)).unwrap();
            let action = bot.action(1000).unwrap();
            game.apply(owner, action, 0, cfg).unwrap();
        }
        assert!(game.ready[owner]);
        for rank in Rank::ALL {
            assert_eq!(
                game.board
                    .iter()
                    .flatten()
                    .filter(|p| p.owner == owner && p.rank == rank)
                    .count(),
                rank.count()
            );
        }
    }
}

#[test]
fn all_levels_deploy_both_orientations_and_play_complete_legal_matches() {
    let cfg = Config {
        quiet_move_limit: 40,
        ..Config::default()
    };
    for level in 1..=9 {
        let mut game = Game::new(0, &cfg);
        let mut bots = [Bot::new(level, 123).unwrap(), Bot::new(level, 456).unwrap()];
        game.start(0, &cfg);
        deploy(&mut game, &mut bots, &cfg);
        for ply in 0..4000 {
            for (owner, bot) in bots.iter_mut().enumerate() {
                bot.observe(&game.view(owner, "test", 0)).unwrap();
            }
            if matches!(game.phase, Phase::Finished { .. }) {
                break;
            }
            let owner = game.turn;
            let action = bots[owner].action(1000).expect("legal move available");
            assert!(matches!(action, Action::Move { .. }));
            game.apply(owner, action, 0, &cfg)
                .unwrap_or_else(|e| panic!("level {level}, ply {ply}: {e}"));
        }
        assert!(
            matches!(game.phase, Phase::Finished { .. }),
            "level {level} did not finish"
        );
    }
}

#[test]
fn undisclosed_rank_fields_cannot_affect_bot_decisions() {
    let cfg = Config::default();
    let mut game = Game::new(0, &cfg);
    game.start(0, &cfg);
    for p in 0..2 {
        game.apply(p, Action::AutoPlace, 0, &cfg).unwrap();
        game.apply(p, Action::Ready, 0, &cfg).unwrap();
    }
    game.turn = 0;
    for level in 1..=9 {
        let mut clean = Bot::new(level, 22).unwrap();
        let mut poisoned = Bot::new(level, 22).unwrap();
        let view = game.view(0, "test", 0);
        let mut raw = view.clone();
        for p in raw.board.iter_mut().flatten().filter(|p| p.owner == 1) {
            p.rank = Some(Rank::Flag);
        }
        clean.observe(&view).unwrap();
        poisoned.observe(&raw).unwrap();
        assert_eq!(clean.action(1000), poisoned.action(1000));
    }
}

#[test]
fn waits_for_opponent_and_claims_only_server_authorized_expiry() {
    let cfg = Config::default();
    let mut game = Game::new(0, &cfg);
    let mut bot = Bot::new(9, 22).unwrap();
    bot.observe(&game.view(0, "test", 0)).unwrap();
    assert_eq!(bot.action(0), None);
    game.phase = Phase::Playing;
    game.turn = 1;
    bot.observe(&game.view(0, "test", 0)).unwrap();
    assert_eq!(bot.action(1_000_000), None);
    game.tick(1_000_000, &cfg);
    bot.observe(&game.view(0, "test", 1_000_000)).unwrap();
    assert_eq!(bot.action(0), Some(Action::ClaimVictory { turn_id: 0 }));
}
