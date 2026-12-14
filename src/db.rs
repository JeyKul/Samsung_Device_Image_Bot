//! The bot's database: one SQLite file next to the bot (DATABASE_PATH)

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::BTreeMap;
use std::sync::Mutex;

pub struct Db(Mutex<Connection>);

/// What an admin can give a user by @username before the bot knows them
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Role {
    /// may use the bot when it is private
    Allow,
    /// admin commands except /allow and /approve
    Approve,
}

impl Role {
    fn table(self) -> &'static str {
        match self {
            Role::Allow => "allowed",
            Role::Approve => "approved",
        }
    }

    fn pending_table(self) -> &'static str {
        match self {
            Role::Allow => "pending_allow",
            Role::Approve => "pending_approve",
        }
    }
}

/// What the watcher last saw of a model: colour -> (SHA-256 of the 330x330 image, its size)
pub type State = BTreeMap<String, (String, u64)>;

impl Db {
    pub fn open(path: &str) -> Result<Self> {
        let c = Connection::open(path)?;
        c.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE IF NOT EXISTS watches (
                 chat_id INTEGER NOT NULL, model TEXT NOT NULL, added INTEGER NOT NULL DEFAULT (unixepoch()),
                 PRIMARY KEY (chat_id, model));
             CREATE TABLE IF NOT EXISTS state (
                 model TEXT NOT NULL, colour TEXT NOT NULL, hash TEXT NOT NULL, size INTEGER NOT NULL,
                 PRIMARY KEY (model, colour));
             CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS allowed (chat_id INTEGER PRIMARY KEY, added INTEGER NOT NULL DEFAULT (unixepoch()));
             CREATE TABLE IF NOT EXISTS subscribers (chat_id INTEGER PRIMARY KEY, added INTEGER NOT NULL DEFAULT (unixepoch()));
             CREATE TABLE IF NOT EXISTS known (
                 model TEXT PRIMARY KEY, name TEXT NOT NULL, found INTEGER NOT NULL DEFAULT (unixepoch()));
             CREATE TABLE IF NOT EXISTS inline_photos (image TEXT PRIMARY KEY, file_id TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS colours (
                 model TEXT NOT NULL, colour TEXT NOT NULL, product_code TEXT NOT NULL DEFAULT '',
                 seen INTEGER NOT NULL DEFAULT (unixepoch()), PRIMARY KEY (model, colour));
             INSERT OR IGNORE INTO colours (model, colour) SELECT model, colour FROM state;
             CREATE TABLE IF NOT EXISTS chats (chat_id INTEGER PRIMARY KEY, seen INTEGER NOT NULL DEFAULT (unixepoch()));
             CREATE TABLE IF NOT EXISTS usernames (
                 username TEXT PRIMARY KEY, user_id INTEGER NOT NULL, seen INTEGER NOT NULL DEFAULT (unixepoch()));
             CREATE TABLE IF NOT EXISTS pending_allow (username TEXT PRIMARY KEY, added INTEGER NOT NULL DEFAULT (unixepoch()));
             CREATE TABLE IF NOT EXISTS approved (user_id INTEGER PRIMARY KEY, added INTEGER NOT NULL DEFAULT (unixepoch()));
             CREATE TABLE IF NOT EXISTS pending_approve (username TEXT PRIMARY KEY, added INTEGER NOT NULL DEFAULT (unixepoch()));
             CREATE TABLE IF NOT EXISTS released (
                 model TEXT PRIMARY KEY, name TEXT NOT NULL, seen INTEGER NOT NULL DEFAULT (unixepoch()));",
        )?;
        Ok(Db(Mutex::new(c)))
    }

    fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// true if newly added
    pub fn watch(&self, chat: i64, model: &str) -> Result<bool> {
        Ok(self.conn().execute("INSERT OR IGNORE INTO watches (chat_id, model) VALUES (?1, ?2)", params![chat, model])? > 0)
    }

    /// true if it was watched
    pub fn unwatch(&self, chat: i64, model: &str) -> Result<bool> {
        let c = self.conn();
        let n = c.execute("DELETE FROM watches WHERE chat_id = ?1 AND model = ?2", params![chat, model])?;
        // nobody watches it any more: forget what was seen
        c.execute("DELETE FROM state WHERE model NOT IN (SELECT model FROM watches)", [])?;
        Ok(n > 0)
    }

    pub fn watched_by(&self, chat: i64) -> Result<Vec<String>> {
        let c = self.conn();
        let mut st = c.prepare("SELECT model FROM watches WHERE chat_id = ?1 ORDER BY model")?;
        let rows = st.query_map(params![chat], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    pub fn all_watched(&self) -> Result<Vec<String>> {
        let c = self.conn();
        let mut st = c.prepare("SELECT DISTINCT model FROM watches ORDER BY model")?;
        let rows = st.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    pub fn watchers(&self, model: &str) -> Result<Vec<i64>> {
        let c = self.conn();
        let mut st = c.prepare("SELECT chat_id FROM watches WHERE model = ?1")?;
        let rows = st.query_map(params![model], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    pub fn state(&self, model: &str) -> Result<State> {
        let c = self.conn();
        let mut st = c.prepare("SELECT colour, hash, size FROM state WHERE model = ?1")?;
        let rows = st
            .query_map(params![model], |r| Ok((r.get::<_, String>(0)?, (r.get::<_, String>(1)?, r.get::<_, i64>(2)? as u64))))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    pub fn set_state(&self, model: &str, state: &State) -> Result<()> {
        let mut c = self.conn();
        let tx = c.transaction()?;
        tx.execute("DELETE FROM state WHERE model = ?1", params![model])?;
        for (colour, (hash, size)) in state {
            tx.execute(
                "INSERT INTO state (model, colour, hash, size) VALUES (?1, ?2, ?3, ?4)",
                params![model, colour, hash, *size as i64],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Users and groups an admin let in with /allow
    pub fn is_allowed(&self, chat: i64) -> Result<bool> {
        Ok(self.conn().query_row("SELECT 1 FROM allowed WHERE chat_id = ?1", params![chat], |_| Ok(())).optional()?.is_some())
    }

    /// true if newly allowed
    pub fn allow(&self, chat: i64) -> Result<bool> {
        Ok(self.conn().execute("INSERT OR IGNORE INTO allowed (chat_id) VALUES (?1)", params![chat])? > 0)
    }

    /// true if it was allowed; its watches go too
    pub fn disallow(&self, chat: i64) -> Result<bool> {
        let c = self.conn();
        let n = c.execute("DELETE FROM allowed WHERE chat_id = ?1", params![chat])?;
        c.execute("DELETE FROM watches WHERE chat_id = ?1", params![chat])?;
        c.execute("DELETE FROM subscribers WHERE chat_id = ?1", params![chat])?;
        c.execute("DELETE FROM state WHERE model NOT IN (SELECT model FROM watches)", [])?;
        Ok(n > 0)
    }

    /// A Telegram user the bot heard from: remembers their @username (Telegram
    /// can't look one up), and grants what an admin gave that @username before
    /// they came (/allow, /approve). Returns what was granted just now.
    pub fn note_user(&self, user: i64, username: &str) -> Result<Vec<Role>> {
        let name = username.to_lowercase();
        let c = self.conn();
        c.execute(
            "INSERT INTO usernames (username, user_id) VALUES (?1, ?2) \
             ON CONFLICT (username) DO UPDATE SET user_id = ?2, seen = unixepoch()",
            params![name, user],
        )?;
        let mut granted = Vec::new();
        for role in [Role::Allow, Role::Approve] {
            if c.execute(&format!("DELETE FROM {} WHERE username = ?1", role.pending_table()), params![name])? > 0
                && c.execute(&format!("INSERT OR IGNORE INTO {} VALUES (?1, unixepoch())", role.table()), params![user])? > 0
            {
                granted.push(role);
            }
        }
        Ok(granted)
    }

    /// Approved users: admin commands except /allow and /approve
    pub fn is_approved(&self, user: i64) -> Result<bool> {
        Ok(self.conn().query_row("SELECT 1 FROM approved WHERE user_id = ?1", params![user], |_| Ok(())).optional()?.is_some())
    }

    /// true if newly approved
    pub fn approve(&self, user: i64) -> Result<bool> {
        Ok(self.conn().execute("INSERT OR IGNORE INTO approved (user_id) VALUES (?1)", params![user])? > 0)
    }

    /// true if it was approved
    pub fn unapprove(&self, user: i64) -> Result<bool> {
        Ok(self.conn().execute("DELETE FROM approved WHERE user_id = ?1", params![user])? > 0)
    }

    pub fn approved(&self) -> Result<Vec<i64>> {
        let c = self.conn();
        let mut st = c.prepare("SELECT user_id FROM approved ORDER BY added")?;
        let rows = st.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    pub fn user_by_name(&self, username: &str) -> Result<Option<i64>> {
        let name = username.to_lowercase();
        Ok(self.conn().query_row("SELECT user_id FROM usernames WHERE username = ?1", params![name], |r| r.get(0)).optional()?)
    }

    /// The user's last seen @username
    pub fn name_of(&self, user: i64) -> Result<Option<String>> {
        Ok(self
            .conn()
            .query_row("SELECT username FROM usernames WHERE user_id = ?1 ORDER BY seen DESC LIMIT 1", params![user], |r| r.get(0))
            .optional()?)
    }

    /// Grant @username the role when they first write to the bot; true if newly added
    pub fn pend(&self, role: Role, username: &str) -> Result<bool> {
        let sql = format!("INSERT OR IGNORE INTO {} (username) VALUES (?1)", role.pending_table());
        Ok(self.conn().execute(&sql, params![username.to_lowercase()])? > 0)
    }

    /// true if it was pending
    pub fn unpend(&self, role: Role, username: &str) -> Result<bool> {
        let sql = format!("DELETE FROM {} WHERE username = ?1", role.pending_table());
        Ok(self.conn().execute(&sql, params![username.to_lowercase()])? > 0)
    }

    pub fn pending(&self, role: Role) -> Result<Vec<String>> {
        let c = self.conn();
        let mut st = c.prepare(&format!("SELECT username FROM {} ORDER BY added", role.pending_table()))?;
        let rows = st.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    pub fn allowed(&self) -> Result<Vec<i64>> {
        let c = self.conn();
        let mut st = c.prepare("SELECT chat_id FROM allowed ORDER BY added")?;
        let rows = st.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    /// (watching chats, watched models)
    pub fn counts(&self) -> Result<(i64, i64)> {
        Ok(self.conn().query_row(
            "SELECT COUNT(DISTINCT chat_id), COUNT(DISTINCT model) FROM watches",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    }

    /// Chats that get every new device (/subscribe)
    pub fn subscribe(&self, chat: i64) -> Result<bool> {
        Ok(self.conn().execute("INSERT OR IGNORE INTO subscribers (chat_id) VALUES (?1)", params![chat])? > 0)
    }

    pub fn unsubscribe(&self, chat: i64) -> Result<bool> {
        Ok(self.conn().execute("DELETE FROM subscribers WHERE chat_id = ?1", params![chat])? > 0)
    }

    pub fn subscribers(&self) -> Result<Vec<i64>> {
        let c = self.conn();
        let mut st = c.prepare("SELECT chat_id FROM subscribers ORDER BY added")?;
        let rows = st.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    pub fn is_subscriber(&self, chat: i64) -> Result<bool> {
        Ok(self.conn().query_row("SELECT 1 FROM subscribers WHERE chat_id = ?1", params![chat], |_| Ok(())).optional()?.is_some())
    }

    /// Models the device finder has seen
    pub fn is_known(&self, model: &str) -> Result<bool> {
        Ok(self.conn().query_row("SELECT 1 FROM known WHERE model = ?1", params![model], |_| Ok(())).optional()?.is_some())
    }

    /// The marketing name the device finder saw a model under
    pub fn known_name(&self, model: &str) -> Result<Option<String>> {
        Ok(self.conn().query_row("SELECT name FROM known WHERE model = ?1", params![model], |r| r.get(0)).optional()?)
    }

    /// Model numbers the product API showed real images for (no placeholder any
    /// more, which doesn't come back): /checkall patterns skip them
    pub fn add_released(&self, models: &[(String, String)]) -> Result<()> {
        let mut c = self.conn();
        let tx = c.transaction()?;
        for (model, name) in models {
            tx.execute("INSERT OR IGNORE INTO released (model, name) VALUES (?1, ?2)", params![model, name])?;
        }
        tx.commit()?;
        Ok(())
    }

    /// model -> marketing name
    pub fn released(&self) -> Result<std::collections::HashMap<String, String>> {
        let c = self.conn();
        let mut st = c.prepare("SELECT model, name FROM released")?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    pub fn add_known(&self, model: &str, name: &str) -> Result<()> {
        self.conn().execute("INSERT OR IGNORE INTO known (model, name) VALUES (?1, ?2)", params![model, name])?;
        Ok(())
    }

    pub fn get_meta(&self, key: &str) -> Result<Option<String>> {
        Ok(self.conn().query_row("SELECT value FROM meta WHERE key = ?1", params![key], |r| r.get(0)).optional()?)
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.conn().execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    /// The model whose marketing name best matches (the shortest name containing it)
    pub fn find_by_name(&self, name: &str) -> Result<Option<(String, String)>> {
        let like = format!("%{}%", name.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
        Ok(self
            .conn()
            .query_row(
                "SELECT model, name FROM known WHERE name LIKE ?1 ESCAPE '\\' ORDER BY length(name), model LIMIT 1",
                params![like],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    /// Telegram's file_id of an image already uploaded for inline results
    pub fn inline_photo(&self, image: &str) -> Result<Option<String>> {
        Ok(self.conn().query_row("SELECT file_id FROM inline_photos WHERE image = ?1", params![image], |r| r.get(0)).optional()?)
    }

    pub fn set_inline_photo(&self, image: &str, file_id: &str) -> Result<()> {
        self.conn().execute("INSERT OR REPLACE INTO inline_photos (image, file_id) VALUES (?1, ?2)", params![image, file_id])?;
        Ok(())
    }

    /// Every chat and user that used the bot, for /broadcast
    pub fn seen(&self, chat: i64) -> Result<()> {
        self.conn().execute("INSERT OR IGNORE INTO chats (chat_id) VALUES (?1)", params![chat])?;
        Ok(())
    }

    /// Everyone /broadcast reaches: chats that used the bot, watch, subscribe or are allowed
    pub fn broadcast_chats(&self) -> Result<Vec<i64>> {
        let c = self.conn();
        let mut st = c.prepare(
            "SELECT chat_id FROM chats UNION SELECT chat_id FROM watches UNION SELECT chat_id FROM subscribers \
             UNION SELECT chat_id FROM allowed",
        )?;
        let rows = st.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    /// A chat that blocked the bot or is gone
    pub fn forget_chat(&self, chat: i64) -> Result<()> {
        self.conn().execute("DELETE FROM chats WHERE chat_id = ?1", params![chat])?;
        Ok(())
    }

    /// A colour of a model and the full product code Samsung gave for it
    pub fn save_colour(&self, model: &str, colour: &str, product_code: &str) -> Result<()> {
        self.conn().execute(
            "INSERT INTO colours (model, colour, product_code) VALUES (?1, ?2, ?3)
             ON CONFLICT (model, colour) DO UPDATE SET seen = unixepoch(),
                 product_code = CASE WHEN excluded.product_code = '' THEN product_code ELSE excluded.product_code END",
            params![model, colour, product_code],
        )?;
        Ok(())
    }

    /// Every colour saved for a model: (colour, product code, '' if unknown)
    pub fn saved_colours(&self, model: &str) -> Result<Vec<(String, String)>> {
        let c = self.conn();
        let mut st = c.prepare("SELECT colour, product_code FROM colours WHERE model = ?1 ORDER BY colour")?;
        let rows = st.query_map(params![model], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }
}

#[cfg(test)]
mod tests {
    use super::{Db, Role};

    #[test]
    fn allow_by_username() {
        let db = Db::open(":memory:").unwrap();
        // someone who wrote before: found by name, any case
        assert!(db.note_user(11, "Alice").unwrap().is_empty());
        assert_eq!(db.user_by_name("alice").unwrap(), Some(11));
        assert_eq!(db.name_of(11).unwrap().as_deref(), Some("alice"));
        assert!(!db.is_allowed(11).unwrap());
        // allowed by name before first contact: let in when they write
        assert!(db.pend(Role::Allow, "Bob").unwrap());
        assert!(!db.pend(Role::Allow, "bob").unwrap());
        assert_eq!(db.pending(Role::Allow).unwrap(), vec!["bob"]);
        assert_eq!(db.note_user(22, "BOB").unwrap(), vec![Role::Allow]);
        assert!(db.is_allowed(22).unwrap());
        assert!(db.pending(Role::Allow).unwrap().is_empty());
        assert!(db.note_user(22, "bob").unwrap().is_empty());
        // taken back before they came
        db.pend(Role::Allow, "carol").unwrap();
        assert!(db.unpend(Role::Allow, "Carol").unwrap());
        assert!(db.note_user(33, "carol").unwrap().is_empty());
        assert!(!db.is_allowed(33).unwrap());
        // approved by name: both roles on first contact
        db.pend(Role::Allow, "dave").unwrap();
        db.pend(Role::Approve, "dave").unwrap();
        assert_eq!(db.note_user(44, "dave").unwrap(), vec![Role::Allow, Role::Approve]);
        assert!(db.is_approved(44).unwrap() && db.is_allowed(44).unwrap());
        assert_eq!(db.approved().unwrap(), vec![44]);
        assert!(db.unapprove(44).unwrap());
        assert!(!db.is_approved(44).unwrap());
    }
}
