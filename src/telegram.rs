//! The few Telegram Bot API calls the bot needs, over plain HTTPS

use anyhow::{bail, Result};
use reqwest::multipart::{Form, Part};
use serde_json::{json, Value};
use std::time::Duration;

pub struct Telegram {
    http: reqwest::Client,
    base: String,
}

/// Text for parse_mode HTML
pub fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

impl Telegram {
    pub fn new(token: &str) -> Self {
        Telegram {
            // longer than getUpdates' long-poll timeout
            http: reqwest::Client::builder().timeout(Duration::from_secs(70)).build().expect("HTTP client"),
            base: format!("https://api.telegram.org/bot{token}"),
        }
    }

    fn result(method: &str, r: Value) -> Result<Value> {
        if r["ok"].as_bool() != Some(true) {
            bail!("Telegram {method}: {}", r["description"].as_str().unwrap_or("failed"));
        }
        Ok(r["result"].clone())
    }

    pub async fn call(&self, method: &str, body: Value) -> Result<Value> {
        let r: Value = self.http.post(format!("{}/{method}", self.base)).json(&body).send().await?.json().await?;
        Self::result(method, r)
    }

    async fn upload(&self, method: &str, form: Form) -> Result<Value> {
        let r: Value = self.http.post(format!("{}/{method}", self.base)).multipart(form).send().await?.json().await?;
        Self::result(method, r)
    }

    pub async fn get_updates(&self, offset: i64) -> Result<Vec<Value>> {
        let r = self
            .call("getUpdates", json!({"offset": offset, "timeout": 50, "allowed_updates": ["message", "channel_post", "callback_query", "inline_query", "chosen_inline_result"]}))
            .await?;
        Ok(r.as_array().cloned().unwrap_or_default())
    }

    pub async fn send_message(&self, chat: i64, text: &str, markup: Option<Value>) -> Result<()> {
        let mut body = json!({"chat_id": chat, "text": text, "parse_mode": "HTML", "link_preview_options": {"is_disabled": true}});
        if let Some(m) = markup {
            body["reply_markup"] = m;
        }
        self.call("sendMessage", body).await.map(|_| ())
    }

    fn png(png: Vec<u8>, name: &str) -> Result<Part> {
        Ok(Part::bytes(png).file_name(name.to_string()).mime_str("image/png")?)
    }

    pub async fn send_photo(&self, chat: i64, png: Vec<u8>, name: &str, caption: &str, markup: Option<Value>) -> Result<()> {
        let mut form = Form::new()
            .text("chat_id", chat.to_string())
            .text("caption", caption.to_string())
            .text("parse_mode", "HTML")
            .part("photo", Self::png(png, name)?);
        if let Some(m) = markup {
            form = form.text("reply_markup", m.to_string());
        }
        self.upload("sendPhoto", form).await.map(|_| ())
    }

    /// Replace the photo and caption of a message the bot sent
    pub async fn edit_photo(&self, chat: i64, message: i64, png: Vec<u8>, name: &str, caption: &str, markup: Option<Value>) -> Result<()> {
        let media = json!({"type": "photo", "media": "attach://photo", "caption": caption, "parse_mode": "HTML"});
        let mut form = Form::new()
            .text("chat_id", chat.to_string())
            .text("message_id", message.to_string())
            .text("media", media.to_string())
            .part("photo", Self::png(png, name)?);
        if let Some(m) = markup {
            form = form.text("reply_markup", m.to_string());
        }
        self.upload("editMessageMedia", form).await.map(|_| ())
    }

    /// Several photos as one album (Telegram takes 2 to 10); the caption goes on the first
    pub async fn send_album(&self, chat: i64, photos: Vec<(Vec<u8>, String)>, caption: &str) -> Result<()> {
        let mut photos = photos;
        if photos.len() == 1 {
            let (png, name) = photos.remove(0);
            return self.send_photo(chat, png, &name, caption, None).await;
        }
        let mut first = true;
        for chunk in photos.chunks(10) {
            let mut media = Vec::new();
            let mut form = Form::new().text("chat_id", chat.to_string());
            for (i, (png, name)) in chunk.iter().enumerate() {
                let mut m = json!({"type": "photo", "media": format!("attach://p{i}")});
                if first {
                    m["caption"] = json!(caption);
                    m["parse_mode"] = json!("HTML");
                    first = false;
                }
                media.push(m);
                form = form.part(format!("p{i}"), Self::png(png.clone(), name)?);
            }
            if chunk.len() == 1 {
                // a lone 11th, 21st, ... photo
                let (png, name) = &chunk[0];
                self.send_photo(chat, png.clone(), name, "", None).await?;
                continue;
            }
            self.upload("sendMediaGroup", form.text("media", Value::Array(media).to_string())).await?;
        }
        Ok(())
    }

    /// The numeric ID of a chat given as an ID or @name (a channel)
    pub async fn chat_id(&self, chat: &str) -> Result<i64> {
        if let Ok(id) = chat.parse::<i64>() {
            return Ok(id);
        }
        let r = self.call("getChat", json!({"chat_id": chat})).await?;
        r["id"].as_i64().ok_or_else(|| anyhow::anyhow!("getChat {chat}: no id"))
    }

    /// The PNG as a file: Telegram turns photos into JPEGs and drops transparency
    pub async fn send_document(&self, chat: i64, png: Vec<u8>, name: &str, caption: &str) -> Result<()> {
        let form = Form::new()
            .text("chat_id", chat.to_string())
            .text("caption", caption.to_string())
            .text("parse_mode", "HTML")
            .part("document", Self::png(png, name)?);
        self.upload("sendDocument", form).await.map(|_| ())
    }

    /// Uploads a photo to a chat and deletes the message again, for its file_id:
    /// inline results can only show photos Telegram already has (or a public URL)
    pub async fn photo_file_id(&self, chat: i64, png: Vec<u8>, name: &str) -> Result<String> {
        let form = Form::new()
            .text("chat_id", chat.to_string())
            .text("disable_notification", "true")
            .part("photo", Self::png(png, name)?);
        let m = self.upload("sendPhoto", form).await?;
        if let Some(id) = m["message_id"].as_i64() {
            if let Err(e) = self.call("deleteMessage", json!({"chat_id": chat, "message_id": id})).await {
                log::warn!("deleting inline upload: {e:#}");
            }
        }
        // sizes come smallest first
        m["photo"].as_array().and_then(|p| p.last()).and_then(|p| p["file_id"].as_str()).map(str::to_string)
            .ok_or_else(|| anyhow::anyhow!("sendPhoto: no file_id"))
    }

    /// A message's id, to delete it later ("please wait")
    /// Replaces a message's text (HTML)
    pub async fn edit_message(&self, chat: i64, message: i64, text: &str) -> Result<()> {
        self.call("editMessageText", json!({"chat_id": chat, "message_id": message, "text": text, "parse_mode": "HTML"})).await?;
        Ok(())
    }

    pub async fn send_message_id(&self, chat: i64, text: &str) -> Result<i64> {
        let r = self.call("sendMessage", json!({"chat_id": chat, "text": text, "parse_mode": "HTML"})).await?;
        r["message_id"].as_i64().ok_or_else(|| anyhow::anyhow!("sendMessage: no message_id"))
    }

    pub async fn delete_message(&self, chat: i64, message: i64) -> Result<()> {
        self.call("deleteMessage", json!({"chat_id": chat, "message_id": message})).await.map(|_| ())
    }

    /// "sending photo…" at the top of the chat, for five seconds or until a message arrives
    pub async fn chat_action(&self, chat: i64, action: &str) -> Result<()> {
        self.call("sendChatAction", json!({"chat_id": chat, "action": action})).await.map(|_| ())
    }

    /// Replace the photo of a message sent through inline mode (a file_id: such
    /// messages take no uploads)
    pub async fn edit_inline_photo(&self, inline_message: &str, file_id: &str, caption: &str, markup: Value) -> Result<()> {
        let media = json!({"type": "photo", "media": file_id, "caption": caption, "parse_mode": "HTML"});
        self.call("editMessageMedia", json!({"inline_message_id": inline_message, "media": media, "reply_markup": markup}))
            .await
            .map(|_| ())
    }

    pub async fn edit_inline_markup(&self, inline_message: &str, markup: Value) -> Result<()> {
        self.call("editMessageReplyMarkup", json!({"inline_message_id": inline_message, "reply_markup": markup})).await.map(|_| ())
    }

    pub async fn answer_inline(&self, id: &str, results: Vec<Value>, button: Option<Value>) -> Result<()> {
        self.answer_inline_for(id, results, button, 300).await
    }

    /// cache_time 0: Telegram asks again (results still loading)
    pub async fn answer_inline_for(&self, id: &str, results: Vec<Value>, button: Option<Value>, cache_time: u32) -> Result<()> {
        let mut body = json!({"inline_query_id": id, "results": results, "cache_time": cache_time});
        if let Some(b) = button {
            body["button"] = b;
        }
        self.call("answerInlineQuery", body).await.map(|_| ())
    }

    pub async fn answer_callback(&self, id: &str, text: Option<&str>) -> Result<()> {
        let mut body = json!({"callback_query_id": id});
        if let Some(t) = text {
            body["text"] = json!(t);
        }
        self.call("answerCallbackQuery", body).await.map(|_| ())
    }
}
