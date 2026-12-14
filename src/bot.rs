//! Commands, colour buttons and the daily watcher

use crate::db::{Db, Role, State};
use crate::samsung::{colour_in_code, looks_generic, ApiEvent, FindProgress, Found, FoundImages, pick, valid_model, Colours, Samsung, NO_COLOUR, PLACEHOLDER_SHA256};
use crate::telegram::{esc, Telegram};
use anyhow::{Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Where every colour is in full size, as a PNG
const SITE: &str = "https://samsungdeviceimage.vercel.app/";

/// Inline answers don't wait for uploads: photos uploaded before come back in
/// milliseconds, the rest keep uploading (no limit) and show when asked again
const INLINE_READY: Duration = Duration::from_millis(1500);
/// Colours of an inline answer whose full-resolution photo is uploaded ahead
const HD_AHEAD: usize = 10;

pub struct Config {
    pub admins: Vec<i64>,
    pub public: bool,
    pub check_every: Duration,
    /// Where new devices and image changes are posted (a channel); else the admins
    pub channel: Option<i64>,
    /// Model number patterns for the device finder: ? (or #) = any digit
    pub discover: Vec<String>,
    /// Chat that inline result photos are uploaded to (and deleted from) once, for their file_id
    pub inline_cache: Option<i64>,
}

pub struct Bot {
    pub tg: Telegram,
    pub samsung: Samsung,
    /// The product API client for bulk scans (SCAN_PROXY: its own VPN exit, its
    /// own rate limit pause); None: the same as `samsung`
    pub scanner: Option<Samsung>,
    pub db: Db,
    pub cfg: Config,
    /// The newest inline query per user: older ones, typed over, are dropped
    pub inline_latest: std::sync::Mutex<std::collections::HashMap<i64, String>>,
    /// Inline photos being uploaded ("model|colour"), so a repeated query doesn't upload them twice
    pub inline_busy: std::sync::Mutex<std::collections::HashSet<String>>,
    /// When the last /checkall started (one every CHECKALL_GAP, admins excepted)
    pub checkall_at: std::sync::Mutex<Option<std::time::Instant>>,
    /// A /checkall is running
    pub checkall_busy: std::sync::atomic::AtomicBool,
    /// When each user last pressed a /checkall result button (one per BUTTON_GAP, admins excepted)
    pub button_at: std::sync::Mutex<std::collections::HashMap<i64, std::time::Instant>>,
}

/// One /checkall result button press per user per this
const BUTTON_GAP: Duration = Duration::from_secs(15);

/// How often a pattern search's live message is updated
const PROGRESS_EVERY: Duration = Duration::from_secs(10);

/// One /checkall per this, for approved users (Samsung's rate limit)
const CHECKALL_GAP: Duration = Duration::from_secs(120);

/// Clears Bot::checkall_busy when a /checkall ends, however it ends
struct Busy<'a>(&'a std::sync::atomic::AtomicBool);

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

const HELP: &str = "<b>Samsung Device Image</b>\n\
Official product images from Samsung's servers, as Samsung's own apps show them.\n\n\
Send a model number, or:\n\
/image <code>SM-S928B</code> – images and colours (also <code>/image SM-S928B ZT</code>)\n\
/watch <code>SM-S958B</code> – message this chat when its images change\n\
/unwatch <code>SM-S958B</code> – stop that\n\
/list – what this chat watches\n\
/check – check this chat's watched models now\n\
/subscribe – get every new Samsung device here, with all colours (works in groups and channels)\n\
/unsubscribe – stop that\n\n\
Galaxy phones, tablets and wearables: the model number (<code>SM-T970</code>). A full product code \
(<code>SM-S918BZKWXSP</code>) opens in the device's own colour.\n\
Galaxy Books, SmartTags, TVs and appliances: the full product code from the label or box \
(<code>NP960XFG-KA1US</code>, <code>EI-T5600BBEGEU</code>, <code>RF23A9771SR/AA</code>).\n\n\
<b>Credit required:</b> free to use, but wherever you publish an image from this bot (articles, posts, videos, \
shop listings, ads, apps), credit it there: <i>Image: Samsung Device Image by JeyKul \
(github.com/JeyKul/Samsung_Device_Image)</i>. The images themselves belong to Samsung.";

/// Under every image the bot sends
const CREDIT: &str = "\n\n📝 Credit required: <a href=\"https://github.com/JeyKul/Samsung_Device_Image\">Samsung Device Image by JeyKul</a>";

/// The credit, also inside the PNG files the bot sends (tEXt chunks, as exiftool and image viewers show them)
const PNG_CREDIT: [(&str, &str); 3] = [
    ("Source", "Samsung Device Image by JeyKul - https://github.com/JeyKul/Samsung_Device_Image"),
    ("Copyright", "Image (c) Samsung Electronics Co., Ltd."),
    ("Disclaimer", "Credit \"Samsung Device Image by JeyKul\" wherever this image is published. See https://github.com/JeyKul/Samsung_Device_Image/blob/main/LICENSE"),
];

/// The PNG with the credit as text chunks right after its header (IHDR)
pub fn png_with_credit(png: Vec<u8>) -> Vec<u8> {
    const SIG: usize = 8;
    if png.len() < SIG + 25 || &png[1..4] != b"PNG" || &png[12..16] != b"IHDR" {
        return png;
    }
    let ihdr_end = SIG + 8 + 13 + 4;
    let mut out = png[..ihdr_end].to_vec();
    for (key, text) in PNG_CREDIT {
        let mut data = b"tEXt".to_vec();
        data.extend_from_slice(key.as_bytes());
        data.push(0);
        data.extend_from_slice(text.as_bytes());
        out.extend_from_slice(&((data.len() - 4) as u32).to_be_bytes());
        out.extend_from_slice(&data);
        out.extend_from_slice(&crc32(&data).to_be_bytes());
    }
    out.extend_from_slice(&png[ihdr_end..]);
    out
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

/// For admins and approved users
const STAFF_HELP: &str = "\n\n<b>Admin</b>\n\
/checkall – run the daily check now\n\
/checkall <code>SM-S95xB</code> – which of these model numbers Samsung knows, and whether it has real images yet \
(<code>x</code> = any digit; a last <code>x</code> after the number = the usual variants B, U, U1, N, 0, W, E); \
devices seen with real images before are skipped, add <code>all</code> to include them\n\
/discover – look for new devices now\n\
/stats – watch counts\n\
/users – who is allowed and approved\n\
/broadcast <code>text</code> – send a message (HTML) to every chat and user of the bot; you get it first as a test";

/// For admins only (ADMIN_USER_IDS)
const OWNER_HELP: &str = "\n\
/allow <code>@username</code> or <code>ID</code> – let a user or group use the bot (or in reply to their message; in a group: /allow alone)\n\
/disallow <code>@username</code> or <code>ID</code> – take that back (its watches go too)\n\
/approve <code>@username</code> or <code>ID</code> – give a user the commands above (or in reply to their message)\n\
/unapprove <code>@username</code> or <code>ID</code> – take that back";

/// The usual variants of a Galaxy model number, for a last x in /checkall
const VARIANTS: [&str; 7] = ["B", "U", "U1", "N", "0", "W", "E"];
/// The most model numbers one /checkall pattern may stand for
const PATTERN_MAX: usize = 10_000;

/// Who an /allow, /approve, ... is about
enum Target {
    Id(i64),
    /// an @username the bot hasn't seen and Telegram doesn't resolve
    Unknown(String),
    /// a reply to a message whose sender can't be told
    Unclear,
    Usage,
}

fn unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn colours_line(codes: &[&String]) -> String {
    codes.iter().map(|c| c.as_str()).collect::<Vec<_>>().join(", ")
}

impl Bot {
    /// The product API client bulk scans use
    fn scan_api(&self) -> &Samsung {
        self.scanner.as_ref().unwrap_or(&self.samsung)
    }

    /// The product API clients, named for admins
    fn api_clients(&self) -> Vec<(&'static str, &Samsung)> {
        let mut v = vec![("lookups", &self.samsung)];
        if let Some(s) = &self.scanner {
            v.push(("scans", s));
        }
        v
    }

    fn is_admin(&self, user: i64) -> bool {
        self.cfg.admins.contains(&user)
    }

    /// Remembers who sent an update by @username, for /allow @username; lets in
    /// someone an admin allowed by name before they first wrote
    async fn note_sender(&self, u: &Value) {
        let from = ["message", "callback_query", "inline_query", "chosen_inline_result"]
            .iter()
            .find_map(|k| u.get(*k))
            .map(|x| &x["from"]);
        let Some(from) = from else { return };
        let (Some(id), Some(name)) = (from["id"].as_i64(), from["username"].as_str()) else { return };
        match self.db.note_user(id, name) {
            Ok(granted) if granted.is_empty() => {}
            Ok(granted) => {
                log::info!("@{name} ({id}): first contact, granted {granted:?}");
                let text = if granted.contains(&Role::Approve) {
                    "You're approved on this bot: you can use it and its admin commands now. /help lists them."
                } else {
                    "You can use this bot now. /help lists what it does."
                };
                let _ = self.tg.send_message(id, text, None).await;
            }
            Err(e) => log::warn!("recording @{name}: {e:#}"),
        }
    }

    /// "123456789" or "@name" as shown to admins: both, where the name is known
    fn who(&self, id: i64) -> String {
        match self.db.name_of(id).ok().flatten() {
            Some(n) => format!("<code>{id}</code> (@{})", esc(&n)),
            None => format!("<code>{id}</code>"),
        }
    }

    /// Admins and approved users: the admin commands but /allow and /approve
    fn is_staff(&self, user: i64) -> bool {
        self.is_admin(user) || self.db.is_approved(user).unwrap_or(false)
    }

    fn may_use(&self, chat: i64, user: i64) -> bool {
        self.cfg.public || self.is_staff(user) || self.db.is_allowed(chat).unwrap_or(false)
    }

    /// Who /allow, /disallow, /approve or /unapprove means: a user picked from
    /// the mention list, an @username or ID, the sender of the message replied
    /// to (or of a message forwarded here), or else the group itself
    async fn target(&self, m: &Value, args: &str, user: i64, group_default: Option<i64>) -> Result<Target> {
        // a user without an @username comes as a text_mention
        let mentioned = m["entities"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|e| e["type"] == "text_mention")
            .and_then(|e| e["user"]["id"].as_i64());
        if let Some(id) = mentioned {
            return Ok(Target::Id(id));
        }
        if let Some(a) = args.split_whitespace().next() {
            if let Ok(id) = a.parse::<i64>() {
                return Ok(Target::Id(id));
            }
            let name = a.trim_start_matches('@');
            let valid = (4..=32).contains(&name.len()) && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            if !valid {
                return Ok(Target::Usage);
            }
            // someone who wrote to the bot, else a public group or channel
            if let Some(id) = self.db.user_by_name(name)? {
                return Ok(Target::Id(id));
            }
            return Ok(match self.tg.chat_id(&format!("@{name}")).await {
                Ok(id) => Target::Id(id),
                Err(_) => Target::Unknown(name.to_string()),
            });
        }
        // in a forum group every message "replies" to its topic's first one: not a reply
        if let Some(r) = m.get("reply_to_message").filter(|r| r.get("forum_topic_created").is_none()) {
            let origin = &r["forward_origin"];
            let sender = if origin.is_object() { &origin["sender_user"] } else { &r["from"] };
            return Ok(match sender["id"].as_i64().filter(|&id| sender["is_bot"] != true && id != user) {
                Some(id) => {
                    if let Some(name) = sender["username"].as_str() {
                        let _ = self.db.note_user(id, name);
                    }
                    Target::Id(id)
                }
                None => Target::Unclear,
            });
        }
        Ok(group_default.map_or(Target::Usage, Target::Id))
    }

    pub async fn handle(self: &Arc<Self>, u: Value) -> Result<()> {
        self.note_sender(&u).await;
        // in a channel the bot is an admin of, posts are messages without a sender
        if let Some(m) = u.get("message").or_else(|| u.get("channel_post")) {
            self.on_message(m).await
        } else if let Some(q) = u.get("callback_query") {
            self.on_callback(q).await
        } else if let Some(q) = u.get("inline_query") {
            self.on_inline(q).await
        } else if let Some(r) = u.get("chosen_inline_result") {
            self.on_chosen(r).await
        } else {
            Ok(())
        }
    }

    async fn on_message(self: &Arc<Self>, m: &Value) -> Result<()> {
        let chat = m["chat"]["id"].as_i64().context("no chat")?;
        let user = m["from"]["id"].as_i64().unwrap_or(0);
        let private = m["chat"]["type"] == "private";
        let Some(text) = m["text"].as_str() else { return Ok(()) };
        let text = text.trim();

        let (cmd, args) = match text.strip_prefix('/') {
            Some(rest) => {
                let mut parts = rest.splitn(2, char::is_whitespace);
                let cmd = parts.next().unwrap_or("").split('@').next().unwrap_or("").to_lowercase();
                (cmd, parts.next().unwrap_or("").trim().to_string())
            }
            // a bare model number in a private chat
            None if private && !text.contains(char::is_whitespace) => ("image".to_string(), text.to_string()),
            None => return Ok(()),
        };

        if !self.may_use(chat, user) {
            if private || cmd == "start" || cmd == "subscribe" {
                let who = match m["chat"]["type"].as_str() {
                    Some("private") => "you",
                    Some("channel") => "this channel",
                    _ => "this group",
                };
                self.tg
                    .send_message(chat, &format!("This bot is private. Ask its owner to add {who}: <code>/allow {chat}</code>"), None)
                    .await?;
            }
            return Ok(());
        }

        if let Err(e) = self.db.seen(chat) {
            log::warn!("recording chat {chat}: {e:#}");
        }
        let admin = self.is_admin(user);
        let staff = admin || self.is_staff(user);
        let model_arg = || args.split_whitespace().next().unwrap_or("").to_uppercase();
        match cmd.as_str() {
            "start" | "help" => {
                let text = match (admin, staff) {
                    (true, _) => format!("{HELP}{STAFF_HELP}{OWNER_HELP}"),
                    (false, true) => format!("{HELP}{STAFF_HELP}"),
                    _ => HELP.to_string(),
                };
                self.tg.send_message(chat, &text, None).await
            }
            "image" | "i" => {
                let model = model_arg();
                let colour = args.split_whitespace().nth(1).map(str::to_uppercase);
                let wait = if valid_model(&model) { self.please_wait(chat, "getting the images from Samsung").await } else { None };
                let r = self.show(chat, &model, colour.as_deref(), None).await;
                if let Some(w) = wait {
                    let _ = self.tg.delete_message(chat, w).await;
                }
                r
            }
            "watch" | "w" => self.watch(chat, &model_arg()).await,
            "unwatch" | "u" => {
                let model = model_arg();
                let text = if self.db.unwatch(chat, &model)? {
                    format!("Stopped watching <code>{}</code>.", esc(&model))
                } else {
                    format!("This chat doesn't watch <code>{}</code>.", esc(&model))
                };
                self.tg.send_message(chat, &text, None).await
            }
            "list" | "l" => self.list(chat).await,
            "subscribe" => {
                let text = if self.db.subscribe(chat)? {
                    "Subscribed: every new Samsung device the bot finds gets posted here with all its colours,                      and again when real images replace a placeholder. /unsubscribe stops it."
                } else {
                    "Already subscribed."
                };
                self.tg.send_message(chat, text, None).await
            }
            "unsubscribe" => {
                let text = if self.db.unsubscribe(chat)? { "Unsubscribed." } else { "This chat isn't subscribed." };
                self.tg.send_message(chat, text, None).await
            }
            "check" => {
                let models = self.db.watched_by(chat)?;
                if models.is_empty() {
                    return self.tg.send_message(chat, "This chat watches nothing yet. Try /watch <code>SM-S958B</code>.", None).await;
                }
                self.tg.send_message(chat, "Checking…", None).await?;
                let changed = self.check(&models).await;
                if changed == 0 {
                    self.tg.send_message(chat, "No changes.", None).await?;
                }
                Ok(())
            }
            "allow" | "disallow" | "approve" | "unapprove" if !admin => Ok(()),
            "users" | "checkall" | "discover" | "stats" | "broadcast" if !staff => Ok(()),
            "broadcast" => {
                if args.is_empty() {
                    return self.tg.send_message(chat, "Usage: <code>/broadcast text</code> (HTML, new lines kept)", None).await;
                }
                // to this chat first: a mistake in the HTML stops it here
                if let Err(e) = self.tg.send_message(chat, &args, None).await {
                    return self.tg.send_message(chat, &format!("Not sent: {}", esc(&format!("{e:#}"))), None).await;
                }
                let mut chats = self.db.broadcast_chats()?;
                chats.extend(self.cfg.channel);
                chats.sort();
                chats.dedup();
                chats.retain(|&c| c != chat);
                self.tg.send_message(chat, &format!("☝️ Sending that to {} chats…", chats.len()), None).await?;
                let bot = self.clone();
                tokio::spawn(async move {
                    let (mut sent, mut gone, mut failed) = (0, 0, 0);
                    for c in chats {
                        match bot.tg.send_message(c, &args, None).await {
                            Ok(()) => sent += 1,
                            Err(e) => {
                                let e = format!("{e:#}");
                                log::info!("broadcast to {c}: {e}");
                                // blocked, deleted, kicked, or never started the bot
                                if e.contains("Forbidden") || e.contains("chat not found") {
                                    gone += 1;
                                    let _ = bot.db.forget_chat(c);
                                } else {
                                    failed += 1;
                                }
                            }
                        }
                        // Telegram allows about 30 messages a second
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                    let text = format!("Broadcast done: {sent} sent, {gone} unreachable (blocked the bot or never started it), {failed} failed.");
                    if let Err(e) = bot.tg.send_message(chat, &text, None).await {
                        log::warn!("{e:#}");
                    }
                });
                Ok(())
            }
            "discover" => {
                self.tg.send_message(chat, "Looking for new devices…", None).await?;
                let text = match self.discover().await {
                    Ok(0) => "No new devices.".to_string(),
                    Ok(n) => format!("Found {n} new devices."),
                    Err(e) => format!("Device finder failed: {}", esc(&format!("{e:#}"))),
                };
                self.tg.send_message(chat, &text, None).await
            }
            "allow" | "disallow" | "approve" | "unapprove" => {
                let role = if cmd.contains("allow") { Role::Allow } else { Role::Approve };
                let grant = cmd == "allow" || cmd == "approve";
                let usage = format!(
                    "Usage: <code>/{cmd} @username</code>, <code>/{cmd} 123456789</code>, or /{cmd} in reply to someone's message (or to a message of theirs forwarded here){}",
                    if role == Role::Allow { ", or /allow alone in a group (a group ID works too)" } else { "" }
                );
                let group_default = (role == Role::Allow && !private).then_some(chat);
                let id = match self.target(m, &args, user, group_default).await? {
                    Target::Id(id) => id,
                    Target::Usage => return self.tg.send_message(chat, &usage, None).await,
                    Target::Unclear => {
                        let text = format!("Can't tell whose message that is (a bot, you, or a forward that hides its sender). Use <code>/{cmd} @username</code> or their ID.");
                        return self.tg.send_message(chat, &text, None).await;
                    }
                    Target::Unknown(name) => {
                        let n = esc(&name);
                        let text = match (grant, role) {
                            (true, _) if !self.db.pend(role, &name)? => format!("@{n} is already waiting for that on first contact."),
                            (true, Role::Allow) => format!("@{n} hasn't written to the bot yet, and Telegram doesn't tell bots who a username is. They get in as soon as they send it anything (/start)."),
                            (true, Role::Approve) => format!("@{n} hasn't written to the bot yet, and Telegram doesn't tell bots who a username is. They're approved as soon as they send it anything (/start)."),
                            (false, _) if self.db.unpend(role, &name)? => format!("Cancelled: @{n} won't get that on first contact."),
                            (false, _) => format!("The bot doesn't know @{n}. Use their ID."),
                        };
                        return self.tg.send_message(chat, &text, None).await;
                    }
                };
                if role == Role::Approve && id < 0 {
                    return self.tg.send_message(chat, "Only people can be approved, not groups or channels.", None).await;
                }
                if let Some(n) = self.db.name_of(id)? {
                    self.db.unpend(role, &n)?;
                }
                let who = self.who(id);
                let text = match (role, grant) {
                    (Role::Allow, true) if self.db.allow(id)? => format!("Allowed {who}."),
                    (Role::Allow, true) => format!("{who} was already allowed."),
                    (Role::Allow, false) if self.db.disallow(id)? => format!("Removed {who} and its watches."),
                    (Role::Allow, false) => format!("{who} wasn't allowed."),
                    (Role::Approve, true) if self.is_admin(id) => format!("{who} is an admin already."),
                    (Role::Approve, true) if self.db.approve(id)? => {
                        let _ = self.tg.send_message(id, "You're approved on this bot: /help lists the admin commands you can use now.", None).await;
                        format!("Approved {who}: they can use /checkall, /discover, /stats, /users and /broadcast.")
                    }
                    (Role::Approve, true) => format!("{who} was already approved."),
                    (Role::Approve, false) if self.db.unapprove(id)? => format!("{who} is no longer approved."),
                    (Role::Approve, false) => format!("{who} wasn't approved."),
                };
                self.tg.send_message(chat, &text, None).await
            }
            "users" => {
                let ids = self.db.allowed()?;
                let pending = self.db.pending(Role::Allow)?;
                let mut text = if ids.is_empty() {
                    "Only admins can use the bot. Add someone with <code>/allow @username</code> or <code>/allow ID</code>.".to_string()
                } else {
                    format!("Allowed:\n{}", ids.iter().map(|&i| self.who(i)).collect::<Vec<_>>().join("\n"))
                };
                if self.cfg.public {
                    text += "\n(PUBLIC is on: everyone may use the bot anyway.)";
                }
                let names = |v: Vec<String>| v.iter().map(|n| format!("@{}", esc(n))).collect::<Vec<_>>().join("\n");
                if !pending.is_empty() {
                    text += &format!("\n\nLet in when they first write:\n{}", names(pending));
                }
                let approved = self.db.approved()?;
                if !approved.is_empty() {
                    text += &format!("\n\nApproved:\n{}", approved.iter().map(|&i| self.who(i)).collect::<Vec<_>>().join("\n"));
                }
                let pending = self.db.pending(Role::Approve)?;
                if !pending.is_empty() {
                    text += &format!("\n\nApproved when they first write:\n{}", names(pending));
                }
                self.tg.send_message(chat, &text, None).await
            }
            "checkall" => {
                let _busy = match self.checkall_gate(chat, admin, !args.is_empty()).await? {
                    Some(b) => b,
                    None => return Ok(()),
                };
                if !args.is_empty() {
                    return self.check_pattern(chat, &args).await;
                }
                let models = self.db.all_watched()?;
                self.tg.send_message(chat, &format!("Checking {} models…", models.len()), None).await?;
                let changed = self.check(&models).await;
                self.db.set_meta("last_check", &unix().to_string())?;
                self.tg.send_message(chat, &format!("Done: {changed} changed."), None).await
            }
            "stats" => {
                let (chats, models) = self.db.counts()?;
                let last = self.db.get_meta("last_check")?.and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
                let ago = if last == 0 { "never".to_string() } else { format!("{} min ago", (unix() - last) / 60) };
                let mut text = format!("{chats} chats watch {models} models. Last daily check: {ago}.");
                for (name, api) in self.api_clients() {
                    text += &match api.api_pause().await {
                        Some(p) => format!("\nProduct API ({name}): ⏳ {}.\nLast error: <i>{}</i>", p.describe(), esc(&p.why)),
                        None => format!("\nProduct API ({name}): ✅ answering."),
                    };
                }
                self.tg.send_message(chat, &text, None).await
            }
            _ if private => self.tg.send_message(chat, "Unknown command. /help lists them.", None).await,
            _ => Ok(()),
        }
    }

    async fn on_callback(self: &Arc<Self>, q: &Value) -> Result<()> {
        let id = q["id"].as_str().unwrap_or("");
        let user = q["from"]["id"].as_i64().unwrap_or(0);
        let chat = q["message"]["chat"]["id"].as_i64().context("no chat")?;
        let message = q["message"]["message_id"].as_i64().context("no message")?;
        if !self.may_use(chat, user) {
            return self.tg.answer_callback(id, Some("Not allowed")).await;
        }
        if let Err(e) = self.db.seen(chat) {
            log::warn!("recording chat {chat}: {e:#}");
        }
        let data = q["data"].as_str().unwrap_or("");
        let mut parts = data.splitn(3, ':');
        let (kind, model, colour) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""), parts.next());
        match kind {
            // another colour: replace the photo
            "c" => {
                let text = match colour {
                    Some(c) if c != NO_COLOUR => format!("⏳ Please wait, loading colour {c}…"),
                    _ => "⏳ Please wait…".to_string(),
                };
                self.tg.answer_callback(id, Some(&text)).await?;
                let _ = self.tg.chat_action(chat, "upload_photo").await;
                self.show(chat, model, colour, Some(message)).await
            }
            // the PNG as a file
            "f" => {
                self.tg.answer_callback(id, Some("⏳ Please wait, sending the PNG…")).await?;
                let _ = self.tg.chat_action(chat, "upload_document").await;
                let colours = self.colours(model, false).await?;
                let colour = colour.unwrap_or(NO_COLOUR);
                if let Some(p) = colours.get(colour) {
                    if let Some((png, _)) = self.samsung.best_png(p).await? {
                        self.tg.send_document(chat, png_with_credit(png), &file_name(model, colour), CREDIT.trim_start()).await?;
                    }
                }
                Ok(())
            }
            // a model from a /checkall pattern search: its images as a new message
            "i" => {
                if !self.is_admin(user) {
                    let wait = {
                        let mut at = self.button_at.lock().unwrap_or_else(|e| e.into_inner());
                        let left = at.get(&user).map_or(Duration::ZERO, |t| BUTTON_GAP.saturating_sub(t.elapsed()));
                        if left.is_zero() {
                            at.retain(|_, t| t.elapsed() < BUTTON_GAP);
                            at.insert(user, std::time::Instant::now());
                        }
                        left
                    };
                    if !wait.is_zero() {
                        let text = format!("⏳ One device every {} s: wait {} s.", BUTTON_GAP.as_secs(), wait.as_secs() + 1);
                        return self.tg.answer_callback(id, Some(&text)).await;
                    }
                }
                self.tg.answer_callback(id, Some("⏳ Please wait, getting the images…")).await?;
                let _ = self.tg.chat_action(chat, "upload_photo").await;
                self.show(chat, model, None, None).await
            }
            "w" => {
                self.tg.answer_callback(id, Some("Watching")).await?;
                self.watch(chat, model).await
            }
            _ => self.tg.answer_callback(id, None).await,
        }
    }

    /// @bot SM-S958B [ZK], @bot Galaxy S27 Ultra [ZK]: a photo per colour (or the one asked for)
    async fn on_inline(self: &Arc<Self>, q: &Value) -> Result<()> {
        let id = q["id"].as_str().context("no inline query id")?;
        let user = q["from"]["id"].as_i64().unwrap_or(0);
        let text = q["query"].as_str().unwrap_or("").split_whitespace().collect::<Vec<_>>().join(" ");
        log::info!("inline query from {user}: {text:?}");
        let hint = |t: &str| Some(json!({"text": t, "start_parameter": "inline"}));
        if !self.may_use(user, user) {
            return self.tg.answer_inline(id, vec![], hint("This bot is private")).await;
        }
        if let Err(e) = self.db.seen(user) {
            log::warn!("recording user {user}: {e:#}");
        }
        if text.len() < 3 {
            return self.tg.answer_inline(id, vec![], hint("Type a model (SM-S958B) or name, then a colour (ZK)")).await;
        }

        // Telegram sends a query per keystroke: wait, and drop this one if a newer one came
        self.inline_latest.lock().unwrap_or_else(|e| e.into_inner()).insert(user, id.to_string());
        tokio::time::sleep(Duration::from_millis(700)).await;
        if self.inline_latest.lock().unwrap_or_else(|e| e.into_inner()).get(&user).map(String::as_str) != Some(id) {
            return Ok(());
        }

        let target = self.inline_target(&text)?;
        log::info!("inline {text:?}: {target:?}");
        let Some((model, colour)) = target else {
            return self.tg.answer_inline(id, vec![], hint(&format!("No device \"{text}\""))).await;
        };
        let colours = match self.colours(&model, false).await {
            Ok(c) => c,
            Err(e) => {
                log::warn!("inline {model}: {e:#}");
                return self.tg.answer_inline(id, vec![], hint("Samsung didn't answer, try again")).await;
            }
        };
        if colours.is_empty() {
            return self.tg.answer_inline(id, vec![], hint(&format!("Samsung has no product data for {model}"))).await;
        }
        let wanted = colour.or_else(|| colour_in_code(&model));
        let sizes: Vec<u64> = colours.values().filter_map(|p| p.largest().map(|i| i.size)).collect();
        let generic = looks_generic(&sizes);
        // the asked-for colour alone; without one (or one Samsung lacks) every colour, black first
        let picked: Vec<&String> = match wanted.as_deref() {
            Some(w) if colours.contains_key(w) => colours.keys().filter(|c| c.as_str() == w).collect(),
            _ => {
                let mut all: Vec<&String> = colours.keys().collect();
                all.sort_by_key(|c| c.as_str() != "ZK");
                all
            }
        };

        // each photo uploads in its own task: what isn't ready at once keeps going
        // until done, so asking again a moment later finds it
        let mut tasks = Vec::new();
        let mut pending = 0;
        for c in picked.iter().take(50) {
            let product = colours[c.as_str()].clone();
            if product.largest().is_none() {
                continue;
            }
            let busy = format!("{model}|{c}");
            if !self.inline_busy.lock().unwrap_or_else(|e| e.into_inner()).insert(busy.clone()) {
                pending += 1; // already uploading for an earlier query
                continue;
            }
            let (me, model, c) = (Arc::clone(self), model.clone(), c.to_string());
            tasks.push(tokio::spawn(async move {
                let r = me.inline_photo(&model, &c, &product, false).await;
                me.inline_busy.lock().unwrap_or_else(|e| e.into_inner()).remove(&busy);
                match r {
                    Ok(f) => Some((c, product, f)),
                    Err(e) => {
                        log::warn!("inline photo {model} {c}: {e:#}");
                        None
                    }
                }
            }));
        }
        // meanwhile the full-resolution versions, one after another, so that when a
        // result is sent on_chosen only has to swap the photo
        let ahead: Vec<(String, crate::samsung::Product)> = picked.iter().take(HD_AHEAD)
            .map(|c| (c.to_string(), colours[c.as_str()].clone())).collect();
        let (me, m) = (Arc::clone(self), model.clone());
        tokio::spawn(async move {
            for (c, product) in ahead {
                let busy = format!("hd|{m}|{c}");
                if !me.inline_busy.lock().unwrap_or_else(|e| e.into_inner()).insert(busy.clone()) {
                    continue;
                }
                if let Err(e) = me.inline_photo(&m, &c, &product, true).await {
                    log::debug!("full resolution ahead {m} {c}: {e:#}");
                }
                me.inline_busy.lock().unwrap_or_else(|e| e.into_inner()).remove(&busy);
            }
        });
        let deadline = tokio::time::Instant::now() + INLINE_READY;
        let mut photos = Vec::new();
        for t in tasks {
            match tokio::time::timeout_at(deadline, t).await {
                Ok(Ok(Some(p))) => photos.push(p),
                Ok(_) => {}
                Err(_) => pending += 1,
            }
        }
        let results: Vec<Value> = photos
            .iter()
            .map(|(c, p, file_id)| {
                let c = c.as_str();
                // the 330x330 for speed; once sent, on_chosen swaps in full resolution
                // (the button is what makes Telegram report the message)
                json!({
                    "type": "photo", "id": format!("{model}:{c}").chars().take(64).collect::<String>(),
                    "photo_file_id": file_id, "title": format!("{} {c}", p.marketing_name),
                    "caption": inline_caption(p, c, generic), "parse_mode": "HTML",
                    "reply_markup": site_button(&model, c, "⏳ Loading full resolution…"),
                })
            })
            .collect();
        if pending > 0 {
            let text = if results.is_empty() {
                "⏳ Please wait, loading the images… type again in a moment".to_string()
            } else {
                format!("⏳ Please wait, {pending} more colour(s) loading… type again in a moment")
            };
            log::info!("inline {model}: {} results, {pending} still loading", results.len());
            return self.tg.answer_inline_for(id, results, hint(&text), 0).await;
        }
        let button = match wanted {
            Some(w) if !colours.contains_key(&w) => hint(&format!("No colour {w}; has {}", colours_line(&colours.keys().collect::<Vec<_>>()))),
            _ => None,
        };
        log::info!("inline {model}: {} results", results.len());
        self.tg.answer_inline(id, results, button).await
    }

    /// Model and colour from an inline query: "SM-S958B ZK", "sm-s958b", "Galaxy S27 Ultra ZK", "S27 Ultra"
    fn inline_target(&self, text: &str) -> Result<Option<(String, Option<String>)>> {
        let words: Vec<&str> = text.split(' ').collect();
        let last = words.last().map(|w| w.to_uppercase()).unwrap_or_default();
        let is_colour = words.len() > 1 && last.len() == 2 && last.bytes().all(|b| b.is_ascii_uppercase());
        let model = words[0].to_uppercase();
        if valid_model(&model) && model.bytes().any(|b| b.is_ascii_digit()) && (words.len() == 1 || (words.len() == 2 && is_colour)) {
            return Ok(Some((model, is_colour.then_some(last))));
        }
        // a name: the whole text ("Galaxy Tab S9 FE"), else without a colour at the end
        if let Some((m, _)) = self.db.find_by_name(text)? {
            return Ok(Some((m, None)));
        }
        if is_colour {
            if let Some((m, _)) = self.db.find_by_name(&words[..words.len() - 1].join(" "))? {
                return Ok(Some((m, Some(last))));
            }
        }
        Ok(None)
    }

    /// An inline result was sent: replace its 330x330 with the full-resolution image
    /// (needs inline feedback on in @BotFather)
    async fn on_chosen(&self, r: &Value) -> Result<()> {
        log::info!("inline result sent: {} (message id: {})", r["result_id"].as_str().unwrap_or("?"),
                   if r["inline_message_id"].is_string() { "yes" } else { "no, so it can't be edited" });
        let Some(message) = r["inline_message_id"].as_str() else {
            return Ok(());
        };
        let id = r["result_id"].as_str().unwrap_or("");
        let (model, colour) = id.rsplit_once(':').context("result id")?;
        let done = site_button(model, colour, "🖼 Full size PNG");
        let colours = self.colours(model, false).await?;
        let Some(product) = colours.get(colour) else {
            return self.tg.edit_inline_markup(message, done).await;
        };
        if self.samsung.hd_url(product).await.is_none() {
            return self.tg.edit_inline_markup(message, done).await; // the 330x330 is all there is
        }
        let sizes: Vec<u64> = colours.values().filter_map(|p| p.largest().map(|i| i.size)).collect();
        let caption = inline_caption(product, colour, looks_generic(&sizes));
        // usually uploaded ahead already; if that is still running, wait for it
        let t = std::time::Instant::now();
        let busy = format!("hd|{model}|{colour}");
        while self.inline_busy.lock().unwrap_or_else(|e| e.into_inner()).contains(&busy) && t.elapsed() < Duration::from_secs(90) {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        let waited = t.elapsed();
        let r = self.inline_photo(model, colour, product, true).await;
        let ready = t.elapsed();
        let r = match r {
            Ok(file_id) => self.tg.edit_inline_photo(message, &file_id, &caption, done).await,
            Err(e) => {
                log::warn!("full resolution for inline {model} {colour}: {e:#}");
                self.tg.edit_inline_markup(message, done).await
            }
        };
        log::info!("inline {model} {colour} sent: full resolution after {:.1}s (waited {:.1}s for the upload ahead, edit {:.1}s)",
                   t.elapsed().as_secs_f32(), waited.as_secs_f32(), (t.elapsed() - ready).as_secs_f32());
        r
    }

    /// "⏳ Please wait, …" while an image is fetched; its id, to delete it after
    async fn please_wait(&self, chat: i64, what: &str) -> Option<i64> {
        let _ = self.tg.chat_action(chat, "upload_photo").await;
        self.tg.send_message_id(chat, &format!("⏳ Please wait, {what}…")).await.ok()
    }

    /// The file_id of a colour's image, uploading it once: the best one (full
    /// resolution where there is one), or the 330x330 (quick, for inline results)
    async fn inline_photo(&self, model: &str, colour: &str, product: &crate::samsung::Product, best: bool) -> Result<String> {
        let small = |img: &crate::samsung::Image| format!("{}|{}", img.download, img.size);
        let key = if best { self.samsung.best_key(product).await } else { product.largest().map(small) };
        if let Some(key) = &key {
            if let Some(f) = self.db.inline_photo(key)? {
                return Ok(f);
            }
        }
        let chat = self.cfg.inline_cache.or(self.cfg.admins.first().copied()).context("no INLINE_CACHE_CHAT or admin to upload to")?;
        let (png, key) = if best {
            self.samsung.best_png(product).await?.context("no image")?
        } else {
            let img = product.largest().context("no image")?;
            (self.samsung.download(img).await?, small(img))
        };
        let (t, kb) = (std::time::Instant::now(), png.len() / 1024);
        let f = self.tg.photo_file_id(chat, png, &file_name(model, colour)).await?;
        log::info!("uploaded {model} {colour} ({kb} KB{}) in {:.1}s", if best { ", full resolution" } else { "" }, t.elapsed().as_secs_f32());
        self.db.set_inline_photo(&key, &f)?;
        Ok(f)
    }

    /// Colours of a model, with the colours saved before; what Samsung answers is saved.
    /// Samsung refuses the colour scan since 4 December 2026, so a colour's saved
    /// product code is the only way left to its images.
    async fn colours(&self, model: &str, fresh: bool) -> Result<crate::samsung::Colours> {
        // a full product code (SM-S918BZKWXSP) is a colour of its model (SM-S918B)
        let base = match colour_in_code(model) {
            Some(_) => &model[..model.len() - 6],
            None => model,
        };
        let saved: Vec<String> = self
            .db
            .saved_colours(base)
            .unwrap_or_default()
            .into_iter()
            .map(|(_, code)| code)
            .filter(|code| !code.is_empty())
            .collect();
        // with either, Samsung's placeholder stands in when Samsung shows nothing
        let name = self.db.known_name(base).unwrap_or_default();
        let colours = self.samsung.colours(model, fresh, &saved, name.as_deref()).await?;
        for (colour, p) in &colours {
            if colour != NO_COLOUR && model.starts_with("SM-") {
                if let Err(e) = self.db.save_colour(base, colour, &p.model_code) {
                    log::warn!("saving colour {base} {colour}: {e:#}");
                }
            }
        }
        Ok(colours)
    }

    /// The 330x330 image of one colour, with a button per colour
    async fn show(&self, chat: i64, model: &str, colour: Option<&str>, edit: Option<i64>) -> Result<()> {
        if !valid_model(model) {
            return self.tg.send_message(chat, "Send a model number such as <code>SM-T970</code> or a product code such as <code>EI-T5600BBEGEU</code>.", None).await;
        }
        let colours = match self.colours(model, false).await {
            Ok(c) => c,
            Err(e) => return self.tg.send_message(chat, &format!("Samsung didn't answer: {}", esc(&e.to_string())), None).await,
        };
        if colours.is_empty() {
            let hint = if model.starts_with("SM-") {
                ""
            } else {
                "\nFor products other than SM- models, send the full product code from the label or box, e.g. <code>EI-T5600BBEGEU</code>."
            };
            return self.tg.send_message(chat, &format!("Samsung has no product data for <code>{}</code>.{hint}", esc(model)), None).await;
        }
        let wanted = colour.map(str::to_string).or_else(|| colour_in_code(model));
        let (colour, missing) = pick(&colours, wanted.as_deref());
        let product = &colours[&colour];
        let Some((png, _)) = self.samsung.best_png(product).await? else {
            return self.tg.send_message(chat, &format!("Samsung has no images for <code>{}</code>.", esc(model)), None).await;
        };

        let sizes: Vec<u64> = colours.values().filter_map(|p| p.largest().map(|i| i.size)).collect();
        let generic = looks_generic(&sizes);
        let mut caption = format!("<b>{}</b>\n<code>{}</code>", esc(&product.marketing_name), esc(&product.model_code));
        if colour != NO_COLOUR {
            caption += &format!(" · colour {colour}");
        }
        if let Some(m) = missing {
            caption += &format!("\nSamsung has no image of colour {} for this model.", esc(&m));
        }
        if generic {
            caption += "\n⚠️ Samsung only has a placeholder image so far. /watch to hear when real ones appear.";
        }
        let base = colour_in_code(model).map_or(model, |_| &model[..model.len() - 6]);
        let without: Vec<String> = self.db.saved_colours(base).unwrap_or_default().into_iter()
            .map(|(c, _)| c).filter(|c| !colours.contains_key(c)).collect();
        if !without.is_empty() {
            caption += &format!("\nAlso comes in {} (no images: Samsung no longer lists those colours).", without.join(", "));
        }
        caption += CREDIT;

        let markup = keyboard(model, &colours, &colour, generic);
        let name = file_name(model, &colour);
        match edit {
            Some(message) => self.tg.edit_photo(chat, message, png, &name, &caption, Some(markup)).await,
            None => self.tg.send_photo(chat, png, &name, &caption, Some(markup)).await,
        }
    }

    async fn watch(&self, chat: i64, model: &str) -> Result<()> {
        if !valid_model(model) {
            return self.tg.send_message(chat, "Usage: /watch <code>SM-S958B</code>", None).await;
        }
        let colours = match self.colours(model, true).await {
            Ok(c) => c,
            Err(e) => return self.tg.send_message(chat, &format!("Samsung didn't answer: {}", esc(&e.to_string())), None).await,
        };
        // a model Samsung doesn't know yet can be watched too: it shows up as a change
        let mut state = self.db.state(model)?;
        if state.is_empty() && !colours.is_empty() {
            state = self.fingerprint(&colours).await?;
            self.db.set_state(model, &state)?;
        }
        let new = self.db.watch(chat, model)?;
        let name = colours.values().next().map(|p| p.marketing_name.as_str()).unwrap_or(model);
        let now = describe(&state);
        let hours = self.cfg.check_every.as_secs() / 3600;
        let text = format!(
            "{} <b>{}</b> (<code>{}</code>).\nNow: {now}\nI check every {hours} h and message this chat when it changes.",
            if new { "Watching" } else { "Already watching" },
            esc(name),
            esc(model)
        );
        self.tg.send_message(chat, &text, None).await
    }

    async fn list(&self, chat: i64) -> Result<()> {
        let models = self.db.watched_by(chat)?;
        if models.is_empty() {
            return self.tg.send_message(chat, "This chat watches nothing yet. Try /watch <code>SM-S958B</code>.", None).await;
        }
        let mut text = String::from("Watching:");
        for m in &models {
            text += &format!("\n• <code>{}</code>: {}", esc(m), describe(&self.db.state(m)?));
        }
        self.tg.send_message(chat, &text, None).await
    }

    /// colour -> (SHA-256 of its 330x330 image, size)
    async fn fingerprint(&self, colours: &Colours) -> Result<State> {
        let mut state = State::new();
        for (colour, p) in colours {
            if let Some(img) = p.largest() {
                if img.is_placeholder() {
                    // our copy of Samsung's placeholder counts as Samsung's file
                    state.insert(colour.clone(), (PLACEHOLDER_SHA256.to_string(), img.size));
                    continue;
                }
                let png = self.samsung.download(img).await?;
                state.insert(colour.clone(), (hex::encode(Sha256::digest(&png)), png.len() as u64));
            }
        }
        Ok(state)
    }

    /// Looks at each model again and messages its watchers about changes.
    /// Returns how many models changed.
    pub async fn check(&self, models: &[String]) -> usize {
        let mut changed = 0;
        for model in models {
            match self.check_one(model).await {
                Ok(true) => changed += 1,
                Ok(false) => {}
                Err(e) => log::warn!("check {model}: {e:#}"),
            }
        }
        changed
    }

    async fn check_one(&self, model: &str) -> Result<bool> {
        let colours = self.colours(model, true).await?;
        if colours.is_empty() {
            return Ok(false); // nothing (yet, or for now): keep what was seen
        }
        let new = self.fingerprint(&colours).await?;
        let old = self.db.state(model)?;
        if new == old {
            return Ok(false);
        }
        self.db.set_state(model, &new)?;

        let added: Vec<&String> = new.keys().filter(|c| !old.contains_key(*c)).collect();
        let gone: Vec<&String> = old.keys().filter(|c| !new.contains_key(*c)).collect();
        let updated: Vec<&String> = new.keys().filter(|c| old.get(*c).is_some_and(|o| o.0 != new[*c].0)).collect();
        let name = colours.values().next().map(|p| p.marketing_name.clone()).unwrap_or_else(|| model.to_string());
        let was_generic = old.is_empty() || looks_generic(&old.values().map(|v| v.1).collect::<Vec<_>>());
        let is_generic = looks_generic(&new.values().map(|v| v.1).collect::<Vec<_>>());

        let mut text = format!("🆕 <b>{}</b> (<code>{}</code>) changed", esc(&name), esc(model));
        if was_generic && !is_generic {
            text += ": real images are out!";
        }
        if old.is_empty() {
            text += &format!("\n• Samsung knows it now: {}", colours_line(&new.keys().collect::<Vec<_>>()));
        } else {
            if !updated.is_empty() {
                text += &format!("\n• new images: {}", colours_line(&updated));
            }
            if !added.is_empty() {
                text += &format!("\n• new colours: {}", colours_line(&added));
            }
            if !gone.is_empty() {
                text += &format!("\n• colours gone: {}", colours_line(&gone));
            }
        }
        let first = updated.first().or(added.first()).map(|c| c.to_string());

        for chat in self.db.watchers(model)? {
            if Some(chat) == self.cfg.channel || self.db.is_subscriber(chat).unwrap_or(false) {
                if let Err(e) = self.post_album(chat, &colours, &text).await {
                    log::warn!("post to channel: {e:#}");
                }
                continue;
            }
            if let Err(e) = self.tg.send_message(chat, &text, None).await {
                log::warn!("notify {chat}: {e:#}");
                continue;
            }
            if let Err(e) = self.show(chat, model, first.as_deref(), None).await {
                log::warn!("notify {chat}: {e:#}");
            }
        }
        log::info!("{model} changed");
        Ok(true)
    }

    /// Where finds go: the channel and subscribed chats; with neither, each admin's private chat
    fn targets(&self) -> Vec<i64> {
        let mut t: Vec<i64> = self.cfg.channel.into_iter().collect();
        for s in self.db.subscribers().unwrap_or_default() {
            if !t.contains(&s) {
                t.push(s);
            }
        }
        if t.is_empty() {
            t = self.cfg.admins.clone();
        }
        t
    }

    /// Every colour's image as one album, with the colours in the caption
    async fn post_album(&self, chat: i64, colours: &Colours, headline: &str) -> Result<()> {
        let mut photos = Vec::new();
        let mut lines = Vec::new();
        for (colour, p) in colours {
            if let Some((png, _)) = self.samsung.best_png(p).await? {
                photos.push((png, file_name(&p.model_code, colour)));
                lines.push(if colour == NO_COLOUR {
                    format!("<code>{}</code>", esc(&p.model_code))
                } else {
                    format!("{colour} · <code>{}</code>", esc(&p.model_code))
                });
            }
        }
        if photos.is_empty() {
            return self.tg.send_message(chat, headline, None).await;
        }
        let sizes: Vec<u64> = colours.values().filter_map(|p| p.largest().map(|i| i.size)).collect();
        let mut caption = format!("{headline}\n\n{}", lines.join("\n"));
        if looks_generic(&sizes) {
            caption += "\n\n⚠️ Placeholder images so far; watching for the real ones.";
        }
        caption += CREDIT;
        self.tg.send_album(chat, photos, &caption).await
    }

    /// Whether a /checkall may run now: one at a time, one every CHECKALL_GAP
    /// (admins excepted), and a pattern search only while Samsung's product API
    /// answers (for an admin, one try at once). Says why not, and returns None.
    async fn checkall_gate(&self, chat: i64, admin: bool, pattern: bool) -> Result<Option<Busy<'_>>> {
        use std::sync::atomic::Ordering;
        if !admin {
            let last = *self.checkall_at.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(at) = last {
                let left = CHECKALL_GAP.saturating_sub(at.elapsed());
                if !left.is_zero() {
                    let text = format!("⏳ One /checkall every {} minutes: the next in {} s.", CHECKALL_GAP.as_secs() / 60, left.as_secs() + 1);
                    self.tg.send_message(chat, &text, None).await?;
                    return Ok(None);
                }
            }
        }
        if pattern {
            if let Some(p) = self.scan_api().api_pause().await {
                let answers = if admin {
                    self.tg.send_message(chat, "⏳ The product API was paused; trying it once…", None).await?;
                    self.scan_api().probe_api(true).await
                } else {
                    self.scan_api().probe_api(false).await
                };
                if !answers {
                    let p = self.scan_api().api_pause().await.unwrap_or(p);
                    let text = format!(
                        "⏳ {}. Lookups still work through Samsung's store; admins get a message when it's back.",
                        p.describe()
                    );
                    self.tg.send_message(chat, &text, None).await?;
                    return Ok(None);
                }
            }
        }
        if self.checkall_busy.swap(true, Ordering::SeqCst) {
            self.tg.send_message(chat, "⏳ A /checkall is running already: wait for its answer.", None).await?;
            return Ok(None);
        }
        *self.checkall_at.lock().unwrap_or_else(|e| e.into_inner()) = Some(std::time::Instant::now());
        Ok(Some(Busy(&self.checkall_busy)))
    }

    /// Watches Samsung's product API while it is paused: retries it when the
    /// pause is over, and tells admins and approved users when a rate limit
    /// starts and ends
    pub async fn api_monitor(self: Arc<Self>) {
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            let mut texts = Vec::new();
            let two = self.scanner.is_some();
            for (name, api) in self.api_clients() {
                if api.api_pause().await.is_some() {
                    api.probe_api(false).await;
                }
                // with a scan VPN, say which exit it is
                let which = if two { format!(" ({name})") } else { String::new() };
                for event in api.take_api_events().await {
                    texts.push(match event {
                        ApiEvent::Limited(why) => format!(
                            "⏳ Samsung stopped answering the product API{which}: a rate limit, most likely. The bot leaves it alone \
                             and tries again after 10, 20, 40, then every 60 minutes; images still come from Samsung's store. \
                             You'll get a message when it's back.\n<i>{}</i>",
                            esc(&why)
                        ),
                        ApiEvent::Back(after) => {
                            let m = after.as_secs() / 60;
                            let took = if m >= 60 { format!("{} h {} min", m / 60, m % 60) } else { format!("{m} min") };
                            format!("✅ Samsung's product API{which} answers again, after {took}.")
                        }
                    });
                }
            }
            for text in texts {
                let mut to = self.cfg.admins.clone();
                to.extend(self.db.approved().unwrap_or_default());
                to.sort();
                to.dedup();
                for c in to {
                    if let Err(e) = self.tg.send_message(c, &text, None).await {
                        log::warn!("telling {c} about the product API: {e:#}");
                    }
                }
            }
        }
    }

    /// Remembers the found models with real images: /checkall patterns skip them
    fn note_released(&self, found: &BTreeMap<String, Found>) {
        let real: Vec<(String, String)> =
            found.iter().filter(|(_, f)| f.images == FoundImages::Real).map(|(m, f)| (m.clone(), f.name.clone())).collect();
        if let Err(e) = self.db.add_released(&real) {
            log::warn!("recording released models: {e:#}");
        }
    }

    /// /checkall PATTERN [all]: which of the model numbers it stands for Samsung
    /// knows, by name, and whether each shows real images or Samsung's
    /// placeholder. Models seen with real images before are skipped, unless "all".
    async fn check_pattern(&self, chat: i64, args: &str) -> Result<()> {
        let codes = match pattern_codes(args) {
            Ok(c) => c,
            Err(e) => return self.tg.send_message(chat, &e, None).await,
        };
        let pattern = args.split_whitespace().next().unwrap_or("").to_uppercase();
        let shown = esc(&pattern);
        let all = args.split_whitespace().nth(1).is_some_and(|a| a.eq_ignore_ascii_case("all"));
        let released = if all { Default::default() } else { self.db.released()? };
        let (skipped, codes): (Vec<String>, Vec<String>) = codes.into_iter().partition(|c| released.contains_key(c));
        let mut skipped_names: Vec<&String> = skipped.iter().filter_map(|c| released.get(c)).collect();
        skipped_names.sort();
        skipped_names.dedup();
        let skip_line = if skipped.is_empty() {
            String::new()
        } else {
            format!(
                "\n⏭ {} released devices skipped ({} numbers, real images seen before): <code>/checkall {shown} all</code> shows them",
                skipped_names.len(),
                skipped.len()
            )
        };
        let wait = self.tg.send_message_id(chat, &format!("🔎 Asking Samsung about {} model numbers ({shown})…", codes.len())).await.ok();
        let t = std::time::Instant::now();
        // the wait message shows how far it is and what it found, every PROGRESS_EVERY
        let progress = std::sync::Mutex::new(FindProgress::default());
        let mut search = std::pin::pin!(self.scan_api().find_progress(&codes, Some(&progress)));
        let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + PROGRESS_EVERY, PROGRESS_EVERY);
        let found = loop {
            tokio::select! {
                r = &mut search => break r,
                _ = tick.tick() => {
                    if let Some(w) = wait {
                        let snapshot = progress.lock().unwrap_or_else(|e| e.into_inner()).clone();
                        let text = progress_text(&shown, &snapshot, t.elapsed(), &skip_line);
                        if let Err(e) = self.tg.edit_message(chat, w, &text).await {
                            log::debug!("progress message: {e:#}");
                        }
                    }
                }
            }
        };
        if let Some(w) = wait {
            let _ = self.tg.delete_message(chat, w).await;
        }
        let found = match found {
            Ok(f) => f,
            Err(e) => return self.tg.send_message(chat, &format!("Samsung didn't answer: {}", esc(&format!("{e:#}"))), None).await,
        };
        self.note_released(&found);
        let took = format!("{} model numbers checked in {:.0} s", codes.len(), t.elapsed().as_secs_f32());
        if found.is_empty() {
            let none = if skipped.is_empty() { "Samsung knows none of them." } else { "nothing new: Samsung knows none of the others." };
            return self.tg.send_message(chat, &format!("🔎 <b>{shown}</b>: {none}{skip_line}\n<i>{took}</i>"), None).await;
        }
        // one line per marketing name, in model number order
        let mut groups: Vec<(String, Vec<(String, FoundImages)>)> = Vec::new();
        for (model, f) in &found {
            match groups.iter_mut().find(|(n, _)| *n == f.name) {
                Some((_, v)) => v.push((model.clone(), f.images)),
                None => groups.push((f.name.clone(), vec![(model.clone(), f.images)])),
            }
        }
        let status = |v: &[(String, FoundImages)]| {
            if v.iter().any(|(_, i)| *i == FoundImages::Real) {
                FoundImages::Real
            } else if v.iter().any(|(_, i)| *i == FoundImages::Placeholder) {
                FoundImages::Placeholder
            } else {
                FoundImages::None
            }
        };
        let count = |want: FoundImages| groups.iter().filter(|(_, v)| status(v) == want).count();
        let (real, placeholder) = (count(FoundImages::Real), count(FoundImages::Placeholder));
        let names: Vec<String> = groups.iter().map(|(n, _)| n.clone()).collect();
        let mut text = format!(
            "🔎 <b>{shown}</b>\nFound {}: <b>{}</b>\n{}",
            groups.len(),
            esc(&short_names(&names)),
            match (real, placeholder) {
                (_, 0) => "🖼 all with real images".to_string(),
                (0, _) => "🫥 all still Samsung's placeholder: not released yet".to_string(),
                (r, p) => format!("🖼 {r} with real images · 🫥 {p} still the placeholder"),
            }
        );
        text += &skip_line;
        let mut lines = Vec::new();
        for (name, v) in &groups {
            let icon = match status(v) {
                FoundImages::Real => "🖼",
                FoundImages::Placeholder => "🫥",
                FoundImages::None => "▫️",
            };
            let codes = v.iter().map(|(m, _)| format!("<code>{}</code>", esc(m))).collect::<Vec<_>>().join(" ");
            lines.push(format!("{icon} <b>{}</b> {codes}", esc(name)));
        }
        let footer = format!("\n\n🖼 real images · 🫥 placeholder · ▫️ none\n<i>{took}</i>");
        // a button per name opens its images (Telegram allows 100; 30 is plenty)
        let buttons: Vec<Value> = groups
            .iter()
            .take(30)
            .map(|(name, v)| json!({"text": format!("📷 {}", name.trim_start_matches("Galaxy ")), "callback_data": format!("i:{}", v[0].0)}))
            .collect();
        let markup = json!({"inline_keyboard": buttons.chunks(2).map(|r| r.to_vec()).collect::<Vec<_>>()});
        // Telegram's limit is 4096 characters a message
        text += "\n";
        for line in lines {
            if text.len() + line.len() + footer.len() > 3900 {
                self.tg.send_message(chat, &text, None).await?;
                text = String::new();
            }
            text += "\n";
            text += &line;
        }
        text += &footer;
        self.tg.send_message(chat, &text, Some(markup)).await
    }

    /// Model numbers a pattern stands for: each ? (or #) is any digit 0-9
    fn expand(pattern: &str) -> Vec<String> {
        let mut out = vec![String::new()];
        for ch in pattern.chars() {
            out = match ch {
                '#' | '?' => out.iter().flat_map(|s| (0..10).map(move |d| format!("{s}{d}"))).collect(),
                c => out.into_iter().map(|mut s| { s.push(c); s }).collect(),
            };
        }
        out
    }

    /// The device finder: asks Samsung about every model number the patterns
    /// stand for (25 per request) and posts the ones it newly knows. A
    /// pattern's first run only records what exists, watching models that
    /// still show a placeholder. Returns how many new devices were found.
    pub async fn discover(&self) -> Result<usize> {
        let mut found = 0;
        for pattern in &self.cfg.discover {
            found += self.discover_pattern(pattern).await?;
        }
        Ok(found)
    }

    async fn discover_pattern(&self, pattern: &str) -> Result<usize> {
        let key = format!("discover_seeded:{pattern}");
        let known = self.scan_api().find(&Self::expand(pattern)).await?;
        self.note_released(&known);
        let seeded = self.db.get_meta(&key)?.is_some();
        let mut found = 0;
        for (model, name) in known.into_iter().map(|(m, f)| (m, f.name)) {
            if self.db.is_known(&model)? {
                continue;
            }
            let colours = self.colours(&model, true).await?;
            let sizes: Vec<u64> = colours.values().filter_map(|p| p.largest().map(|i| i.size)).collect();
            let generic = looks_generic(&sizes);
            if seeded || generic {
                // watch it, so the real images get posted when they appear
                if !colours.is_empty() && self.db.state(&model)?.is_empty() {
                    let state = self.fingerprint(&colours).await?;
                    self.db.set_state(&model, &state)?;
                }
                for chat in self.targets() {
                    self.db.watch(chat, &model)?;
                }
            }
            if seeded {
                let headline = format!("📱 New device: <b>{}</b> (<code>{}</code>)", esc(&name), esc(&model));
                for chat in self.targets() {
                    if let Err(e) = self.post_album(chat, &colours, &headline).await {
                        log::warn!("announce {model} to {chat}: {e:#}");
                    }
                }
                found += 1;
            }
            self.db.add_known(&model, &name)?;
            log::info!("device finder: {model} ({name}){}", if seeded { " is new" } else { "" });
        }
        self.db.set_meta(&key, "1")?;
        log::info!("device finder: {pattern} done, {found} new");
        Ok(found)
    }

    /// Runs the check every `check_every`, also across restarts
    pub async fn watcher(self: Arc<Self>) {
        loop {
            let last = self.db.get_meta("last_check").ok().flatten().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
            let due = last + self.cfg.check_every.as_secs();
            let now = unix();
            if now < due {
                tokio::time::sleep(Duration::from_secs((due - now).min(3600))).await;
                continue;
            }
            match self.discover().await {
                Ok(n) => log::info!("device finder: {n} new"),
                Err(e) => log::warn!("device finder: {e:#}"),
            }
            let models = self.db.all_watched().unwrap_or_default();
            log::info!("daily check: {} models", models.len());
            let changed = self.check(&models).await;
            log::info!("daily check done: {changed} changed");
            if let Err(e) = self.db.set_meta("last_check", &unix().to_string()) {
                log::warn!("saving last check: {e:#}");
            }
        }
    }
}

/// Caption of an inline photo
fn inline_caption(p: &crate::samsung::Product, colour: &str, generic: bool) -> String {
    let mut caption = format!("<b>{}</b>\n<code>{}</code>", esc(&p.marketing_name), esc(&p.model_code));
    if colour != NO_COLOUR {
        caption += &format!(" · colour {colour}");
    }
    if generic {
        caption += "\n⚠️ Samsung only has a placeholder image so far.";
    }
    caption + CREDIT
}

/// One button to the colour's page on the website
fn site_button(model: &str, colour: &str, label: &str) -> Value {
    let mut url = format!("{SITE}?model={}", model.replace('/', "%2F"));
    if colour != NO_COLOUR {
        url += &format!("&color={colour}");
    }
    json!({"inline_keyboard": [[{"text": label, "url": url}]]})
}

fn file_name(model: &str, colour: &str) -> String {
    format!("{}_{colour}.png", model.replace('/', "_"))
}

/// "5 colours (LI, ZB, …), placeholder images only" and similar
fn describe(state: &State) -> String {
    if state.is_empty() {
        return "Samsung has no product data yet".to_string();
    }
    let codes: Vec<&String> = state.keys().filter(|c| c.as_str() != NO_COLOUR).collect();
    let kind = if looks_generic(&state.values().map(|v| v.1).collect::<Vec<_>>()) {
        "placeholder image only"
    } else {
        "real images"
    };
    if codes.is_empty() {
        kind.to_string()
    } else {
        format!("{} colour{} ({}), {kind}", codes.len(), if codes.len() == 1 { "" } else { "s" }, colours_line(&codes))
    }
}

fn keyboard(model: &str, colours: &Colours, current: &str, generic: bool) -> Value {
    let mut rows: Vec<Vec<Value>> = Vec::new();
    if !(colours.len() == 1 && colours.contains_key(NO_COLOUR)) {
        let buttons: Vec<Value> = colours
            .keys()
            .map(|c| {
                let label = if c == current { format!("✅ {c}") } else { c.clone() };
                json!({"text": label, "callback_data": format!("c:{model}:{c}")})
            })
            .collect();
        rows.extend(buttons.chunks(5).map(|r| r.to_vec()));
    }
    let mut last = vec![json!({"text": "📄 PNG file", "callback_data": format!("f:{model}:{current}")})];
    if generic {
        last.push(json!({"text": "🔔 Watch", "callback_data": format!("w:{model}")}));
    }
    rows.push(last);
    json!({ "inline_keyboard": rows })
}

#[cfg(test)]
mod tests {
    #[test]
    fn png_credit_chunks() {
        assert_eq!(super::crc32(b"IEND"), 0xAE42_6082);
        // 1x1 PNG
        let png: Vec<u8> = [
            &b"\x89PNG\r\n\x1a\n"[..],
            b"\0\0\0\x0dIHDR\0\0\0\x01\0\0\0\x01\x08\x06\0\0\0\x1f\x15\xc4\x89",
            b"\0\0\0\0IEND\xae\x42\x60\x82",
        ]
        .concat();
        let out = super::png_with_credit(png.clone());
        assert!(out.len() > png.len());
    }
}

/// The model numbers a /checkall pattern stands for. In a Galaxy number (SM-)
/// after its series letter, x, ? and # are any digit, and an x right after the
/// three-digit number is any of the usual VARIANTS (SM-S95xx: SM-S950B ... SM-S959E).
/// Elsewhere (NP960XFG, EI-T5600) only ? and # are, as X is part of such codes.
fn pattern_codes(pattern: &str) -> std::result::Result<Vec<String>, String> {
    const USAGE: &str = "Usage: <code>/checkall SM-S95xB</code>: <code>x</code> is any digit, and a last <code>x</code> after the number \
                         any of the usual variants (B, U, U1, N, 0, W, E): <code>/checkall SM-S9xxx</code>. Up to 10,000 model numbers.";
    let p = pattern.split_whitespace().next().unwrap_or("");
    if p.is_empty() || p.len() > 24 || !p.chars().all(|c| c.is_ascii_alphanumeric() || "-/?#".contains(c)) {
        return Err(USAGE.to_string());
    }
    let galaxy = p.len() > 4 && p[..3].eq_ignore_ascii_case("SM-");
    let wild = |i: usize, c: char| c == '?' || c == '#' || (galaxy && i >= 4 && c.eq_ignore_ascii_case(&'x'));
    let chars: Vec<char> = p.chars().collect();
    // SM-S95xx: the number is three characters after the series letter, then the variant
    let variant_at = (galaxy && chars.len() == 8 && wild(7, chars[7]) && chars[4..7].iter().enumerate().all(|(k, c)| c.is_ascii_digit() || wild(k + 4, *c)))
        .then_some(7);
    let mut out = vec![String::new()];
    for (i, &c) in chars.iter().enumerate() {
        let options: Vec<String> = if Some(i) == variant_at {
            VARIANTS.iter().map(|v| v.to_string()).collect()
        } else if wild(i, c) {
            (0..10).map(|d| d.to_string()).collect()
        } else {
            vec![c.to_ascii_uppercase().to_string()]
        };
        if out.len() * options.len() > PATTERN_MAX {
            return Err(format!("That's more than {PATTERN_MAX} model numbers; narrow it down. {USAGE}"));
        }
        out = out.iter().flat_map(|s| options.iter().map(move |o| format!("{s}{o}"))).collect();
    }
    Ok(out)
}

/// The live message of a /checkall pattern search: a bar, the time left, and
/// the devices found so far, placeholders (the unreleased ones) first
fn progress_text(shown: &str, p: &FindProgress, elapsed: Duration, skip_line: &str) -> String {
    let total = p.total.max(1);
    let filled = p.done * 10 / total;
    let bar = format!("{}{}", "▓".repeat(filled), "░".repeat(10 - filled));
    let left = if p.done == 0 {
        String::new()
    } else {
        let secs = elapsed.as_secs_f32() / p.done as f32 * (total - p.done) as f32;
        if secs >= 60.0 { format!(" · about {} min {} s left", secs as u64 / 60, secs as u64 % 60) } else { format!(" · about {} s left", secs as u64 + 1) }
    };
    let names = |want: FoundImages| {
        let mut v: Vec<String> = Vec::new();
        for f in p.found.values().filter(|f| f.images == want) {
            if !v.contains(&f.name) {
                v.push(f.name.clone());
            }
        }
        v
    };
    let (placeholder, real) = (names(FoundImages::Placeholder), names(FoundImages::Real));
    let mut text = format!(
        "🔎 <b>{shown}</b>: {} of {} requests\n{bar} {}%{left}{skip_line}\n",
        p.done,
        p.total,
        p.done * 100 / total
    );
    if placeholder.is_empty() && real.is_empty() {
        text += "\nNothing found yet…";
    }
    let cut = |v: &[String]| {
        let s = short_names(v);
        if s.len() > 1500 { format!("{}…", &s[..s.floor_char_boundary(1500)]) } else { s }
    };
    if !placeholder.is_empty() {
        text += &format!("\n🫥 <b>{} not released yet:</b> {}", placeholder.len(), esc(&cut(&placeholder)));
    }
    if !real.is_empty() {
        text += &format!("\n🖼 {} with real images: {}", real.len(), esc(&cut(&real)));
    }
    text
}

/// "Galaxy S27, +, Pro, Ultra": a name that extends the one before it shows only what it adds
fn short_names(names: &[String]) -> String {
    let mut out: Vec<&str> = Vec::new();
    let mut base: Option<&str> = None;
    for n in names {
        match base {
            Some(b) if n.len() > b.len() && n.starts_with(b) => out.push(n[b.len()..].trim()),
            _ => {
                out.push(n);
                base = Some(n);
            }
        }
    }
    out.join(", ")
}

#[cfg(test)]
mod pattern_tests {
    use super::{pattern_codes, short_names};

    #[test]
    fn patterns() {
        let c = pattern_codes("SM-S95xB").unwrap();
        assert_eq!(c.len(), 10);
        assert_eq!(c[8], "SM-S958B");
        let c = pattern_codes("sm-s95xx").unwrap();
        assert_eq!(c.len(), 70);
        assert!(c.contains(&"SM-S958U1".to_string()) && c.contains(&"SM-S9500".to_string()));
        // the series letter is never a wildcard
        let c = pattern_codes("SM-X91x").unwrap();
        assert_eq!(c.len(), 10);
        assert_eq!(c[6], "SM-X916");
        assert_eq!(pattern_codes("SM-Sxxxx").unwrap().len(), 7000);
        assert!(pattern_codes("SM-Sxxxxx").is_err());
        // X is part of other codes
        assert_eq!(pattern_codes("NP960XF#-KA1US").unwrap().len(), 10);
        assert!(pattern_codes("SM-S958B; rm").is_err());
        assert_eq!(pattern_codes("SM-S958B extra").unwrap(), vec!["SM-S958B"]);
        assert!(pattern_codes("<b>").is_err());
    }

    #[test]
    fn progress() {
        use crate::samsung::{FindProgress, Found, FoundImages};
        let mut p = FindProgress { done: 120, total: 280, ..Default::default() };
        for (m, n, i) in [("SM-S952B", "Galaxy S27", FoundImages::Placeholder), ("SM-S956B", "Galaxy S27+", FoundImages::Placeholder),
                          ("SM-S958B", "Galaxy S27 Ultra", FoundImages::Placeholder), ("SM-S908B", "Galaxy S22 Ultra", FoundImages::Real)] {
            p.found.insert(m.to_string(), Found { name: n.to_string(), images: i });
        }
        let t = super::progress_text("SM-SXXXX", &p, std::time::Duration::from_secs(80), "");
        println!("{t}");
        assert!(t.contains("120 of 280") && t.contains("▓▓▓▓░░░░░░ 42%") && t.contains("1 min 46 s left"));
        assert!(t.contains("3 not released yet:</b> Galaxy S27, +, Ultra") && t.contains("1 with real images: Galaxy S22 Ultra"));
    }

    #[test]
    fn names() {
        let n = |v: &[&str]| short_names(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(n(&["Galaxy S27", "Galaxy S27+", "Galaxy S27 Pro", "Galaxy S27 Ultra"]), "Galaxy S27, +, Pro, Ultra");
        assert_eq!(n(&["Galaxy S26", "Galaxy S26 Ultra", "Galaxy S27", "Galaxy S27+"]), "Galaxy S26, Ultra, Galaxy S27, +");
        assert_eq!(n(&["Galaxy S27 Ultra", "Galaxy S27"]), "Galaxy S27 Ultra, Galaxy S27");
    }
}
