//! Samsung's product API, as Samsung's Settings app uses it through SCPMAgent
//! (com.samsung.android.scpm). No Samsung account: a made-up device registers
//! for a device token. Full write-up: https://github.com/JeyKul/Samsung_Device_Image

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::Mutex;

const APP_ID: &str = "o5xg4fkos4"; // SCPMAgent's Samsung Cloud app id
const APP_VERSION: &str = "3.3.11.2";
const CORE_SDK: &str = "1.2.000012";
const DOS_SDK: &str = "1.0.0807";
const CLIENT_MODEL: &str = "SM-T970";
const BUILD: &str = "T970XXS7DXH1";
const SDK: &str = "30";
const RELEASE: &str = "11";
const CSC: &str = "DBT";
const CC3: &str = "DEU";

/// Colour key of a product without colour variants (Galaxy Book, SmartTag, TV, ...)
pub const NO_COLOUR: &str = "00";
/// How long a lookup is reused for /image (the watcher always asks fresh)
const LOOKUP_TTL: Duration = Duration::from_secs(6 * 3600);

#[derive(Clone, Debug)]
pub struct Image {
    pub size: u64,
    pub download: String,
}

#[derive(Clone, Debug)]
pub struct Product {
    pub model_code: String,
    pub marketing_name: String,
    pub images: Vec<Image>,
}

impl Product {
    /// The 330x330 image (the largest Samsung keeps)
    pub fn largest(&self) -> Option<&Image> {
        self.images.iter().max_by_key(|i| i.size)
    }
}

/// colour code -> product
pub type Colours = BTreeMap<String, Product>;

struct Session {
    odm: String,
    auth: String,
    expires: Instant,
}

pub struct Samsung {
    http: reqwest::Client,
    session: Mutex<Option<Session>>,
    cache: Mutex<HashMap<String, (Instant, Colours)>>,
}

fn ua(lib: &str, ver: &str) -> String {
    format!("{CLIENT_MODEL}; {BUILD}; com.samsung.android.scpm={APP_VERSION}; android sdk={SDK}, sw={RELEASE}; {lib}={ver};")
}

/// DeviceId.generateStrongDeviceIDHash: PBKDF2WithHmacSHA1, salt "LINDOR", 30 rounds, 128 bits
fn strong_id(s: &str) -> String {
    let mut out = [0u8; 16];
    pbkdf2::pbkdf2_hmac::<sha1::Sha1>(s.as_bytes(), b"LINDOR", 30, &mut out);
    hex::encode(out)
}

fn rand_hex(n: usize) -> String {
    hex::encode((0..n).map(|_| rand::random::<u8>()).collect::<Vec<_>>())
}

fn now_ms() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
}

/// Samsung's own reason ("rmsg") when it refuses a request, or the start of the reply
fn why(body: &str) -> String {
    if let Ok(v) = serde_json::from_str::<Value>(body) {
        if let Some(m) = v["rmsg"].as_str().or(v["message"].as_str()) {
            return m.to_string();
        }
    }
    body.chars().take(200).collect()
}

fn parse_product(v: &Value) -> Option<Product> {
    let images = v["images"]
        .as_array()?
        .iter()
        .filter_map(|i| {
            Some(Image {
                size: i["file"]["size"].as_u64()?,
                download: i["file"]["downloadApi"].as_str()?.to_string(),
            })
        })
        .collect();
    Some(Product {
        model_code: v["modelCode"].as_str().unwrap_or("").to_string(),
        marketing_name: v["marketingName"].as_str().unwrap_or("").to_string(),
        images,
    })
}

fn colour_of(v: &Value) -> String {
    v["color"].as_str().filter(|c| !c.is_empty()).unwrap_or(NO_COLOUR).to_string()
}

/// A model number (SM-T970) or full product code (EI-T5600BBEGEU, RF23A9771SR/AA)
pub fn valid_model(m: &str) -> bool {
    let b = m.as_bytes();
    (4..=24).contains(&b.len())
        && b[0].is_ascii_alphanumeric()
        && b.iter().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == b'-' || *c == b'/')
}

/// A full Galaxy product code carries the device's colour: model, two colour
/// letters, one letter, three-letter CSC (SM-A810SZSBSKC: ZS)
pub fn colour_in_code(m: &str) -> Option<String> {
    let b = m.as_bytes();
    if !m.starts_with("SM-") || b.len() < 14 || !b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'-') {
        return None;
    }
    let c = &m[m.len() - 6..m.len() - 4];
    c.bytes().all(|x| x.is_ascii_uppercase()).then(|| c.to_string())
}

/// The colour to show: the one asked for, else black (ZK), else the first.
/// Also returns the asked-for colour when Samsung has no images of it.
pub fn pick(colours: &Colours, wanted: Option<&str>) -> (String, Option<String>) {
    if let Some(w) = wanted {
        if colours.contains_key(w) {
            return (w.to_string(), None);
        }
    }
    let fallback = if colours.contains_key("ZK") { "ZK".to_string() } else { colours.keys().next().cloned().unwrap_or_default() };
    (fallback, wanted.map(str::to_string))
}

/// Samsung's placeholder for products whose pictures are not ready: one small
/// grey device (15714 bytes for SM-S958B) shared by every colour
pub fn looks_generic(sizes: &[u64]) -> bool {
    match sizes {
        [] => false,
        [one] => *one < 20_000,
        [first, rest @ ..] => rest.iter().all(|s| s == first),
    }
}

impl Samsung {
    pub fn new() -> Self {
        Samsung {
            http: reqwest::Client::builder().timeout(Duration::from_secs(30)).build().expect("HTTP client"),
            session: Mutex::new(None),
            cache: Mutex::new(HashMap::new()),
        }
    }

    async fn register(&self) -> Result<Session> {
        let r = self
            .http
            .get("https://ers.samsungcloud.com/ers/v1/endpoints")
            .header("x-sc-app-id", APP_ID)
            .header("x-sc-device-model", CLIENT_MODEL)
            .header("x-sc-os-type", "android")
            .header("x-sc-os-version", SDK)
            .header("x-sc-network-mnc", "")
            .header("x-sc-network-mcc", "")
            .header("x-sc-device-csc", CSC)
            .header("x-sc-device-cc", CC3)
            .header("User-Agent", ua("core", CORE_SDK))
            .send()
            .await?;
        if !r.status().is_success() {
            let st = r.status();
            bail!("endpoint discovery failed ({st}: {})", why(&r.text().await.unwrap_or_default()));
        }
        let ers: Value = r.json().await?;
        let play = ers["play"].as_str().context("no play endpoint")?;
        let odm = ers["odm"].as_str().context("no odm endpoint")?.to_string();

        // a random device: Samsung only sees hashes of made-up ids
        let body = json!({
            "app": {"version": APP_VERSION, "sdkVersion": CORE_SDK},
            "device": {"osType": "android", "osVersion": SDK, "platformVersion": "30000", "type": "tablet",
                       "countryCode": CC3, "modelName": CLIENT_MODEL, "alias": "Galaxy Tab S7+",
                       "osUserId": "0", "osUserInfoFlag": "0", "modelCode": CLIENT_MODEL, "csc": CSC},
        });
        let r = self
            .http
            .post(format!("{play}/identity/v2/device/register?deviceCurrentTime={}", now_ms()))
            .header("User-Agent", ua("core", CORE_SDK))
            .header("x-sc-app-id", APP_ID)
            .header("x-sc-cdid", strong_id(&rand_hex(8)))
            .header("x-sc-pdid", strong_id(&format!("R{}", rand_hex(5).to_uppercase())))
            .json(&body)
            .send()
            .await?;
        if !r.status().is_success() {
            let st = r.status();
            bail!("device registration failed ({st}: {})", why(&r.text().await.unwrap_or_default()));
        }
        let j: Value = r.json().await?;
        let tok = j["tokens"]
            .as_array()
            .and_then(|t| t.iter().find(|t| t["type"] == "device"))
            .context("no device token")?;
        let ttl = tok["expiresIn"].as_u64().unwrap_or(3600).saturating_sub(60);
        Ok(Session {
            odm,
            auth: format!("Bearer {}", tok["accessToken"].as_str().context("no access token")?),
            expires: Instant::now() + Duration::from_secs(ttl),
        })
    }

    /// (odm base URL, Authorization header); one registration shared by all callers
    async fn auth(&self) -> Result<(String, String)> {
        let mut s = self.session.lock().await;
        if s.as_ref().map_or(true, |s| Instant::now() > s.expires) {
            *s = Some(self.register().await?);
        }
        let s = s.as_ref().unwrap();
        Ok((s.odm.clone(), s.auth.clone()))
    }

    async fn request(&self, path: &str, body: Option<&Value>) -> Result<reqwest::Response> {
        for _ in 0..2 {
            let (odm, auth) = self.auth().await?;
            let url = format!("{odm}{path}");
            let rq = match body {
                Some(b) => self.http.post(url).json(b),
                None => self.http.get(url),
            };
            let r = rq
                .header("User-Agent", ua("dos", DOS_SDK))
                .header("Authorization", auth)
                .header("x-sc-network", "wifi")
                .send()
                .await?;
            if r.status() != reqwest::StatusCode::UNAUTHORIZED {
                return Ok(r);
            }
            *self.session.lock().await = None;
        }
        bail!("Samsung refused the token")
    }

    async fn post(&self, path: &str, body: Value) -> Result<Value> {
        let r = self.request(path, Some(&body)).await?;
        if !r.status().is_success() {
            let st = r.status();
            bail!("product lookup failed ({st}: {})", why(&r.text().await.unwrap_or_default()));
        }
        Ok(r.json().await?)
    }

    /// Every colour Samsung has images of. There is no listing call, so all 676
    /// two-letter codes are asked for, 100 per request (Samsung's maximum).
    async fn scan(&self, model: &str) -> Result<Colours> {
        let codes: Vec<String> = (b'A'..=b'Z')
            .flat_map(|a| (b'A'..=b'Z').map(move |b| format!("{}{}", a as char, b as char)))
            .collect();
        let requests = codes.chunks(100).map(|chunk| {
            let pairs: Vec<Value> = chunk.iter().map(|c| json!({"modelName": model, "color": c})).collect();
            self.post("/pki/v2/products/fetch-by-model-names-and-colors", json!({"modelNamesAndColors": pairs}))
        });
        let mut found = Colours::new();
        for j in futures::future::try_join_all(requests).await? {
            if let Some(obj) = j["products"][model].as_object() {
                for (c, p) in obj {
                    if let Some(p) = parse_product(p) {
                        found.insert(c.clone(), p);
                    }
                }
            }
        }
        Ok(found)
    }

    /// The model's default product, when no colour variants are known
    async fn default_colour(&self, model: &str) -> Result<Colours> {
        let j = self.post("/pki/v2/products/fetch", json!({"modelNames": [model]})).await?;
        let p = &j["products"][model];
        Ok(parse_product(p).map(|pr| Colours::from([(colour_of(p), pr)])).unwrap_or_default())
    }

    /// The product with this full product code. Galaxy Books, SmartTags, TVs and
    /// appliances are known only this way, one colour per code.
    async fn by_code(&self, code: &str) -> Result<Colours> {
        let j = self.post("/pki/v1/products/fetch", json!({"modelCodes": [code]})).await?;
        let p = j["products"].as_array().and_then(|ps| ps.iter().find(|p| p["modelCode"] == code));
        Ok(p.and_then(|p| parse_product(p).map(|pr| Colours::from([(colour_of(p), pr)]))).unwrap_or_default())
    }

    /// Which of these model numbers Samsung knows (up to 100): model -> marketing name
    pub async fn known(&self, models: &[String]) -> Result<BTreeMap<String, String>> {
        let mut out = BTreeMap::new();
        for chunk in models.chunks(100) {
            let j = self.post("/pki/v2/products/fetch", json!({"modelNames": chunk})).await?;
            if let Some(obj) = j["products"].as_object() {
                for (m, p) in obj {
                    out.insert(m.clone(), p["marketingName"].as_str().unwrap_or(m).to_string());
                }
            }
        }
        Ok(out)
    }

    /// The products with these full product codes (100 per request), by colour
    async fn by_codes(&self, codes: &[String]) -> Result<Colours> {
        let mut found = Colours::new();
        for chunk in codes.chunks(100) {
            let j = self.post("/pki/v1/products/fetch", json!({"modelCodes": chunk})).await?;
            for p in j["products"].as_array().into_iter().flatten() {
                if let Some(pr) = parse_product(p) {
                    found.entry(colour_of(p)).or_insert(pr);
                }
            }
        }
        Ok(found)
    }

    /// Rebuild the colour list without the blocked scan: the default product
    /// carries a full code (SM-S928B -> SM-S928BZK4EUB), whose two colour letters
    /// we swap for every code and look up by product code, which Samsung allows.
    async fn reconstruct(&self, model: &str) -> Result<Colours> {
        let j = self.post("/pki/v2/products/fetch", json!({"modelNames": [model]})).await?;
        let p = &j["products"][model];
        let (Some(code), colour) = (p["modelCode"].as_str(), colour_of(p)) else {
            return Ok(Colours::new());
        };
        // a product without colour variants: just itself
        if colour.len() != 2 || colour == NO_COLOUR {
            return Ok(parse_product(p).map(|pr| Colours::from([(colour, pr)])).unwrap_or_default());
        }
        // where the colour sits in the code, from the model-name prefix onward
        let start = model.len().saturating_sub(2);
        let Some(at) = code.get(start..).and_then(|s| s.find(&colour)).map(|rel| start + rel) else {
            return Ok(Colours::new());
        };
        let codes: Vec<String> = (b'A'..=b'Z')
            .flat_map(|a| (b'A'..=b'Z').map(move |b| (a, b)))
            .map(|(a, b)| format!("{}{}{}{}", &code[..at], a as char, b as char, &code[at + 2..]))
            .collect();
        self.by_codes(&codes).await
    }

    /// `saved`: product codes of colours seen before. Since Samsung refuses the
    /// colour scan, they are the only way to the images of the other colours.
    async fn lookup(&self, model: &str, saved: &[String]) -> Result<Colours> {
        // the colour scan refuses names outside SM- (400 "Invalid request body")
        if model.starts_with("SM-") {
            // Since 4 December 2026 Samsung refuses the colour scan to device tokens
            // (403 "allowedScope: scpm.device"). Then rebuild the list from the full
            // product code instead. The scan is still tried first, so colours return
            // the moment Samsung allows it again.
            let c = match self.scan(model).await {
                Ok(c) => c,
                Err(e) if format!("{e:#}").contains("403") => {
                    log::debug!("colour scan {model} refused, reconstructing: {e:#}");
                    self.reconstruct(model).await.unwrap_or_default()
                }
                Err(e) => return Err(e),
            };
            if !c.is_empty() {
                return self.with_saved(model, c, saved).await;
            }
            let mut c = self.default_colour(model).await?;
            if c.is_empty() {
                c = self.by_code(model).await?;
            }
            self.with_saved(model, c, saved).await
        } else {
            let c = self.by_code(model).await?;
            if !c.is_empty() {
                return Ok(c);
            }
            self.default_colour(model).await
        }
    }

    /// Add the images of saved colours not already present, by their product code
    async fn with_saved(&self, model: &str, mut c: Colours, saved: &[String]) -> Result<Colours> {
        let more: Vec<String> = saved.iter().filter(|code| !c.values().any(|p| &p.model_code == *code)).cloned().collect();
        if !more.is_empty() {
            match self.by_codes(&more).await {
                Ok(extra) => {
                    for (colour, p) in extra {
                        c.entry(colour).or_insert(p);
                    }
                }
                Err(e) => log::warn!("saved colours of {model}: {e:#}"),
            }
        }
        Ok(c)
    }

    /// Colours of a model; `fresh` skips the cache (the watcher); `saved` as for lookup
    pub async fn colours(&self, model: &str, fresh: bool, saved: &[String]) -> Result<Colours> {
        if !fresh {
            if let Some((at, c)) = self.cache.lock().await.get(model) {
                if at.elapsed() < LOOKUP_TTL {
                    return Ok(c.clone());
                }
            }
        }
        let c = self.lookup(model, saved).await?;
        let mut cache = self.cache.lock().await;
        if cache.len() > 500 {
            cache.clear();
        }
        cache.insert(model.to_string(), (Instant::now(), c.clone()));
        Ok(c)
    }

    /// An image file (PNG); the download URLs need the token too
    pub async fn download(&self, image: &Image) -> Result<Vec<u8>> {
        let r = self.request(&image.download, None).await?;
        if !r.status().is_success() {
            let st = r.status();
            bail!("image download failed ({st}: {})", why(&r.text().await.unwrap_or_default()));
        }
        Ok(r.bytes().await?.to_vec())
    }
}
