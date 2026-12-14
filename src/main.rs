//! Samsung Device Image as a Telegram bot, with a daily watcher for new images.
//! Settings come from .env (see .env.example).

mod bot;
mod db;
mod samsung;
mod telegram;

use anyhow::{Context, Result};
use bot::{Bot, Config};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;

fn env(key: &str) -> Option<String> {
    std::env::var(key).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

#[tokio::main]
async fn main() -> Result<()> {
    dotenvy::dotenv().ok();
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    let token = env("TELEGRAM_BOT_TOKEN").context("TELEGRAM_BOT_TOKEN is not set (see .env.example)")?;
    let admins = env("ADMIN_USER_IDS")
        .unwrap_or_default()
        .split(',')
        .filter_map(|s| s.trim().parse::<i64>().ok())
        .collect::<Vec<_>>();
    let public = env("PUBLIC").is_some_and(|v| matches!(v.to_lowercase().as_str(), "1" | "true" | "yes"));
    let hours: u64 = env("CHECK_INTERVAL_HOURS").and_then(|v| v.parse().ok()).filter(|h| *h > 0).unwrap_or(24);
    let db_path = env("DATABASE_PATH").unwrap_or_else(|| "bot.db".to_string());
    if admins.is_empty() && !public {
        log::warn!("no ADMIN_USER_IDS and PUBLIC is off: nobody can use the bot");
    }

    let discover = env("DISCOVER")
        .unwrap_or_else(|| "SM-S???B,SM-A???B,SM-M???B,SM-F???B,SM-X???,SM-X???B,SM-T???".to_string())
        .split(',')
        .map(|p| p.trim().to_uppercase())
        .filter(|p| !p.is_empty() && p != "OFF")
        .collect::<Vec<_>>();
    let tg = telegram::Telegram::new(&token);
    let channel = match env("CHANNEL_ID") {
        Some(c) => Some(tg.chat_id(&c).await.with_context(|| format!("CHANNEL_ID {c}: is the bot an admin there?"))?),
        None => None,
    };
    let inline_cache = env("INLINE_CACHE_CHAT").and_then(|v| v.parse::<i64>().ok());

    let bot = Arc::new(Bot {
        tg,
        samsung: samsung::Samsung::new(),
        // bulk scans (/checkall patterns, the device finder) through their own VPN exit
        scanner: match env("SCAN_PROXY") {
            Some(p) => {
                log::info!("bulk scans through {p}");
                Some(samsung::Samsung::with_proxy(Some(&p)).with_context(|| format!("SCAN_PROXY {p}"))?)
            }
            None => None,
        },
        db: db::Db::open(&db_path).with_context(|| format!("opening {db_path}"))?,
        cfg: Config { admins, public, check_every: Duration::from_secs(hours * 3600), channel, discover, inline_cache },
        inline_latest: Default::default(),
        inline_busy: Default::default(),
        checkall_at: Default::default(),
        checkall_busy: Default::default(),
        button_at: Default::default(),
    });

    let me = bot.tg.call("getMe", json!({})).await.context("Telegram rejected the token")?;
    log::info!("running as @{}, database {db_path}, check every {hours} h", me["username"].as_str().unwrap_or("?"));
    match bot.cfg.channel {
        Some(c) => log::info!("posting finds to channel {c}"),
        None => log::info!("no CHANNEL_ID: finds go to the admins"),
    }
    let commands = json!({"commands": [
        {"command": "image", "description": "Images and colours of a model"},
        {"command": "watch", "description": "Message this chat when a model's images change"},
        {"command": "unwatch", "description": "Stop watching a model"},
        {"command": "list", "description": "What this chat watches"},
        {"command": "subscribe", "description": "Get every new Samsung device in this chat"},
        {"command": "unsubscribe", "description": "Stop new-device posts"},
        {"command": "check", "description": "Check this chat's watched models now"},
        {"command": "help", "description": "How to use the bot"},
    ]});
    if let Err(e) = bot.tg.call("setMyCommands", commands).await {
        log::warn!("setMyCommands: {e:#}");
    }

    tokio::spawn(bot.clone().watcher());
    tokio::spawn(bot.clone().api_monitor());

    let poll = {
        let bot = bot.clone();
        async move {
            let mut offset = 0;
            loop {
                match bot.tg.get_updates(offset).await {
                    Ok(updates) => {
                        for u in updates {
                            offset = offset.max(u["update_id"].as_i64().unwrap_or(0) + 1);
                            let bot = bot.clone();
                            tokio::spawn(async move {
                                if let Err(e) = bot.handle(u).await {
                                    log::warn!("{e:#}");
                                }
                            });
                        }
                    }
                    Err(e) => {
                        log::warn!("getUpdates: {e:#}");
                        tokio::time::sleep(Duration::from_secs(5)).await;
                    }
                }
            }
        }
    };

    tokio::select! {
        _ = poll => {}
        _ = shutdown() => log::info!("stopping"),
    }
    Ok(())
}

async fn shutdown() {
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
}
