//! Samsung's product images, asked for as sparingly as possible:
//!
//! 1. The model's real retail codes (SM-S928BZKGEUB, ...) come from Samsung's
//!    public support search, one request per model, so no colour is guessed.
//! 2. Each colour's images come from the public product store Samsung Account
//!    uses (resources.samsungosp.com, static files on CloudFront): no account,
//!    no token, one small JSON per colour.
//! 3. Full resolution (1920x1280, transparent): each colour's support page on
//!    samsung.com shows the shop's gallery image of that product code, which
//!    Samsung's image server hands out at its original size. Looked up only when
//!    an image is sent; the 330x330 store image stays the fallback and what the
//!    watcher compares.
//! 4. Only what the store lacks (unreleased models, placeholders) goes to the
//!    product API Samsung's Settings app uses through SCPMAgent
//!    (com.samsung.android.scpm), with a made-up device's token, and then as
//!    one batched request for real codes.
//! 5. When nothing above knows the model: the product API's default product
//!    (/pki/v1; its 676-colour scan needs a system app's token since December
//!    2026), the colour scan on the public store (every colour, revision and
//!    market of the model's region, as HEAD requests), Samsung's placeholder for
//!    a model Samsung told us about before (saved colours, the device finder),
//!    and last that default product.
//!
//! Full write-up: https://github.com/JeyKul/Samsung_Device_Image

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::Mutex;

/// Model codes per product API request. Samsung answers 400 to a request of 30
/// or more codes of which only a few exist (seen December 2026), which is what
/// the device finder's guesses look like; 29 and fewer always pass.
const API_BATCH: usize = 25;
/// Gap between the product API requests of a pattern search (one at a time):
/// thousands of them in a few minutes made Samsung stop answering (December 2026)
const FIND_GAP: Duration = Duration::from_millis(250);
const APP_ID: &str = "o5xg4fkos4"; // SCPMAgent's Samsung Cloud app id
const APP_VERSION: &str = "9.0.09.2"; // SCPMAgent 9.0.09.2 (Dec 2026); stale versions get a 400 at the PKI gateway
const CORE_SDK: &str = "1.2.1003";
const DOS_SDK: &str = "1.2.1003";
const CLIENT_MODEL: &str = "SM-T970";
const BUILD: &str = "T970XXS7DXH1";
const SDK: &str = "30";
const RELEASE: &str = "11";
const ONEUI: &str = "3.0.0";
const CSC: &str = "DBT";
const CC3: &str = "DEU";

/// Samsung Account's public product store: <code>.json names the PNGs
const STORE: &str = "https://resources.samsungosp.com/v1/products/";
/// Samsung's support search, per storefront (siteCd); the US and Korea have their own
const SUPPORT: &str = "https://esapi.samsung.com/support/search/suggestdetail/v6";
const US_SUPPORT: &str = "https://www.samsung.com/us/api/support/v2/accounts/me/search/query";
const KOREA_SUPPORT: &str = "https://sribsrch.ecom.samsung.com/estoresearch-api/v1/scom/sec/suggestedSupportSearch";
const PUBLIC_UA: &str = "SamsungDeviceImage/1.0 (+https://github.com/JeyKul/Samsung_Device_Image)";
/// Markets (the last three letters of a retail code) the store most often keeps
/// a colour under, most likely first (from Galaxy Companion's device_image.py)
const MARKETS: [&str; 20] = [
    "EUB", "XAR", "XSA", "KOO", "INS", "EUX", "XEF", "DBT", "XEO", "ITV", "XEU", "PHE", "XXV", "XID", "ZTO", "XME", "XNZ",
    "TGY", "XTC", "CHN",
];
/// Retail codes tried in the store per colour before the product API is asked
const STORE_TRIES: usize = 4;
/// Samsung Korea's support sitemap: its search answers five codes at most
const KOREA_SITEMAP: &str = "https://www.samsung.com/sec/support/sitemap.xml";
const SITEMAP_TTL: Duration = Duration::from_secs(24 * 3600);
/// Pages of support search results read per storefront at most
const SEARCH_PAGES: usize = 5;
/// Samsung's image server (Scene7): the shop's gallery images, any size up to the original
const IMAGES: &str = "https://images.samsung.com/is/image/samsung/";
/// Support pages read per colour at most to find its full-resolution image
const HD_TRIES: usize = 6;
const HD_TTL: Duration = Duration::from_secs(24 * 3600);
/// Browser-like: samsung.com serves its support pages to browsers
const PAGE_UA: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Safari/537.36";

/// How long the product API is asked at most per request
const API_TIMEOUT: Duration = Duration::from_secs(10);
/// Left alone after Samsung stops answering (a rate limit: it drops the requests):
/// 10, 20, 40, then 60 minutes between tries
const LIMIT_PAUSE: [u64; 4] = [10, 20, 40, 60];
/// Left alone after a server error
const ERROR_PAUSE: Duration = Duration::from_secs(5 * 60);

/// Revision letters (the letter after the colour) the store colour scan tries
const SCAN_REVISIONS: &str = "ABCDEF";
/// HEAD requests the store colour scan has in flight at once
const SCAN_PARALLEL: usize = 32;
/// A store colour scan's result is kept this long (it is thousands of requests)
const SCAN_TTL: Duration = Duration::from_secs(24 * 3600);

/// Samsung's placeholder for products whose pictures are not ready: the product
/// API's file "verification-1", one grey device for every model and colour. Since
/// the product API stopped answering, the bot keeps its own copy, recovered from
/// its earlier upload of it; path and size stay Samsung's, so the photo uploaded
/// to Telegram then is found again.
pub const PLACEHOLDER_FILE: &str = "/pki/v1/files/verification-1";
pub const PLACEHOLDER_SIZE: u64 = 15714;
/// SHA-256 of Samsung's file, as the watcher saved it (the copy differs a little)
pub const PLACEHOLDER_SHA256: &str = "1526f2b45a7eb1a0ae949ce64efd302f3f43c02398f47f3c073dd83b5cdfdc87";
const PLACEHOLDER_PNG: &[u8] = include_bytes!("../assets/placeholder.png");

/// Colour key of a product without colour variants (Galaxy Book, SmartTag, TV, ...)
pub const NO_COLOUR: &str = "00";
/// How long a lookup is reused for /image (the watcher always asks fresh)
const LOOKUP_TTL: Duration = Duration::from_secs(6 * 3600);

#[derive(Clone, Debug)]
pub struct Image {
    pub size: u64,
    /// A public store URL, or a product API path that needs the token
    pub download: String,
    pub public: bool,
}

impl Image {
    /// Samsung's placeholder (our copy of it)
    pub fn is_placeholder(&self) -> bool {
        self.download == PLACEHOLDER_FILE
    }
}

#[derive(Clone, Debug)]
pub struct Product {
    pub model_code: String,
    pub marketing_name: String,
    pub images: Vec<Image>,
    /// Every retail code of this colour (for its full-resolution image)
    pub codes: Vec<String>,
}

impl Product {
    /// The 330x330 image (the largest Samsung keeps)
    pub fn largest(&self) -> Option<&Image> {
        self.images.iter().max_by_key(|i| i.size)
    }
}

/// A model number the product API knows (Samsung::find)
#[derive(Clone, Debug)]
pub struct Found {
    pub name: String,
    pub images: FoundImages,
}

/// How far a find_progress is: requests done of total, and what it found so far
#[derive(Clone, Debug, Default)]
pub struct FindProgress {
    pub done: usize,
    pub total: usize,
    pub found: BTreeMap<String, Found>,
}

/// What a found model's default product shows
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FoundImages {
    Real,
    /// Samsung's "about to be released" image
    Placeholder,
    None,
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
    /// Retail codes in Samsung Korea's support sitemap, read at most once a day
    korea: Mutex<Option<(Instant, Vec<String>)>>,
    /// Full-resolution image per colour (its model code), None = there is none
    hd: Mutex<HashMap<String, (Instant, Option<String>)>>,
    /// Store colour scans: model -> the retail codes found; one scan at a time
    scans: Mutex<HashMap<String, (Instant, Vec<String>)>>,
    scan_lock: Mutex<()>,
    /// Set while the product API is left alone (rate limit or server error)
    api_pause: Mutex<Option<ApiPause>>,
    /// Rate limit started / ended, for the bot to tell its admins
    api_events: Mutex<Vec<ApiEvent>>,
}

/// The product API is left alone until `next_try`
#[derive(Clone, Debug)]
pub struct ApiPause {
    pub since: Instant,
    pub next_try: Instant,
    /// failed tries in a row
    pub strikes: usize,
    /// a rate limit (Samsung stopped answering), not a server error
    pub limited: bool,
    pub why: String,
}

impl ApiPause {
    /// "rate limiting us for 12 min, next try in 8 min"
    pub fn describe(&self) -> String {
        let mins = |d: Duration| (d.as_secs() + 59) / 60;
        format!(
            "{} for {} min, next try in {} min",
            if self.limited { "Samsung is rate limiting the product API" } else { "Samsung's product API is failing" },
            self.since.elapsed().as_secs() / 60,
            mins(self.next_try.saturating_duration_since(Instant::now()))
        )
    }
}

#[derive(Clone, Debug)]
pub enum ApiEvent {
    Limited(String),
    Back(Duration),
}

/// How a product API call failed
enum Failure {
    /// no answer, a dropped connection, 429, a refused registration: Samsung is limiting us
    Limited,
    /// 5xx: Samsung's trouble
    Server,
    /// this request only (400 for a batch, 403 for a scope): the API itself is fine
    Request,
}

fn ua(lib: &str, ver: &str) -> String {
    format!("{CLIENT_MODEL}; {BUILD}; com.samsung.android.scpm={APP_VERSION}; android sdk={SDK}, sw={RELEASE}, oneui={ONEUI}; {lib}={ver}, kmx=NONE, sa=NONE;")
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
                public: false,
            })
        })
        .collect();
    Some(Product {
        model_code: v["modelCode"].as_str().unwrap_or("").to_string(),
        marketing_name: v["marketingName"].as_str().unwrap_or("").to_string(),
        images,
        codes: Vec::new(),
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


/// Model-number prefixes a retail code of this model starts with: Wi-Fi tablets,
/// watches and earbuds add an N (SM-T970 -> SM-T970NDBEEUB), US unlocked
/// models drop the 1 (SM-S928U1 -> SM-S928UZKAXAA)
fn retail_prefixes(model: &str) -> Vec<String> {
    let mut p = vec![model.to_string()];
    if let Some(m) = model.strip_suffix("U1") {
        p.push(format!("{m}U"));
    }
    let b = model.as_bytes();
    if b.len() == 7 && model.starts_with("SM-") && matches!(b[3], b'R' | b'T' | b'X') && b[4..].iter().all(u8::is_ascii_digit) {
        p.push(format!("{model}N"));
    }
    p
}

/// A retail code of this model: one of its prefixes and six letters or digits
fn is_retail_code(prefixes: &[String], code: &str) -> bool {
    prefixes.iter().any(|p| {
        code.strip_prefix(p.as_str())
            .is_some_and(|rest| rest.len() == 6 && rest.bytes().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()))
    })
}

/// The colour of a retail code: the two letters before its last four (SM-S928BZKGEUB: ZK)
fn retail_colour(code: &str) -> Option<String> {
    let c = code.get(code.len().checked_sub(6)?..code.len() - 4)?;
    c.bytes().all(|x| x.is_ascii_uppercase()).then(|| c.to_string())
}

/// The model of a Galaxy Book: two letters, three digits, two to four letters
/// or digits (NP750XQA), bare or from a full code (NP750XQA-KB1UK -> NP750XQA)
fn laptop_model(code: &str) -> Option<&str> {
    let m = code.split('-').next()?;
    let b = m.as_bytes();
    ((7..=9).contains(&b.len())
        && b[..2].iter().all(u8::is_ascii_uppercase)
        && b[2..5].iter().all(u8::is_ascii_digit)
        && b[5..].iter().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()))
    .then_some(m)
}

/// A full code of this Galaxy Book model: model, "-", three to six letters or digits (NP750XQA-KB1UK)
fn is_laptop_code(model: &str, code: &str) -> bool {
    code.strip_prefix(model)
        .and_then(|r| r.strip_prefix('-'))
        .is_some_and(|r| (3..=6).contains(&r.len()) && r.bytes().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()))
}

/// Support storefronts likely to list this model, most likely first
fn storefronts(model: &str) -> &'static [&'static str] {
    if !model.starts_with("SM-") {
        return &["uk", "us", "de"]; // Galaxy Book
    }
    let digits = |s: &[u8]| s.iter().all(u8::is_ascii_digit);
    let tail = model.as_bytes().get(4..).unwrap_or_default(); // after "SM-" and the series letter
    if tail.len() == 4 && digits(tail) {
        &["cn", "hk"] // SM-S9280: China
    } else if tail.len() == 4 && digits(&tail[..3]) && tail[3] == b'N' {
        &["sec"] // SM-S928N: Korea
    } else if model.ends_with('U') || model.ends_with("U1") || model.ends_with('W') {
        &["us"]
    } else {
        &["uk", "de", "in"]
    }
}

/// The model codes a support sitemap links to (/support/model/SM-S928NZKEKOO/)
fn sitemap_codes(xml: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(at) = rest.find("/support/model") {
        rest = &rest[at + "/support/model".len()..];
        if let Some(tail) = rest.strip_prefix('/').or_else(|| rest.strip_prefix('.')) {
            let end = tail.find(|c: char| !(c.is_ascii_alphanumeric() || c == '-')).unwrap_or(tail.len());
            if end > 0 {
                out.push(tail[..end].to_ascii_uppercase());
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Countries whose samsung.com shop sells a market's products (the last three letters of a retail code)
fn shop_sites(code: &str) -> &'static [&'static str] {
    match code.get(code.len().saturating_sub(3)..).unwrap_or("") {
        "EUB" => &["uk", "de"],
        "EUE" | "EUX" | "DBT" => &["de"],
        "XEU" => &["uk"],
        "XEF" => &["fr"],
        "ITV" => &["it"],
        "PHE" => &["es"],
        "XEO" => &["pl"],
        "INS" => &["in"],
        "XSA" => &["au"],
        "XNZ" => &["nz"],
        "XID" => &["id"],
        "XXV" => &["vn"],
        "XTC" => &["ph"],
        "XME" => &["ae"],
        "TGY" => &["hk"],
        "ZTO" => &["br"],
        _ => &[],
    }
}

/// The gallery image of this product code on a support page
/// (//images.samsung.com/is/image/samsung/p6pim/uk/2401/gallery/uk-...-sm-s928bzkgeub-539463970)
fn gallery_image(html: &str, code: &str) -> Option<String> {
    let needle = "//images.samsung.com/is/image/samsung/p6pim/";
    let code = code.to_ascii_lowercase();
    let mut rest = html;
    while let Some(at) = rest.find(needle) {
        rest = &rest[at + needle.len()..];
        let end = rest.find(|c: char| matches!(c, '"' | '\'' | '?' | '$' | ' ' | ')' | '\\') || c.is_whitespace()).unwrap_or(rest.len());
        let path = &rest[..end];
        if path.contains(&code) && path.bytes().all(|b| b.is_ascii_alphanumeric() || b"/-_.".contains(&b)) {
            return Some(format!("{IMAGES}p6pim/{path}?fmt=png-alpha"));
        }
    }
    None
}

/// Markets the store colour scan tries for a model: those of its region
fn scan_markets(model: &str) -> &'static [&'static str] {
    match storefronts(model).first().copied() {
        Some("sec") => &["KOO"],
        Some("cn") => &["CHC"],
        Some("us") if model.ends_with('W') => &["XAC"],
        Some("us") => &["XAA"],
        _ => &["EUB", "INS"],
    }
}

/// Every retail code the store colour scan asks for: each prefix of the model,
/// a colour, a revision letter and a market. The colours are the ones written
/// down for the model before, if any (a few dozen requests), else all 676 two-letter codes.
fn scan_codes(model: &str, known: &[String]) -> Vec<String> {
    let colours: Vec<String> = if known.is_empty() {
        let letters = || (b'A'..=b'Z').map(|c| c as char);
        letters().flat_map(|a| letters().map(move |b| format!("{a}{b}"))).collect()
    } else {
        known.to_vec()
    };
    let mut out = Vec::new();
    for prefix in retail_prefixes(model).iter().filter(|p| !p.ends_with("U1")) {
        for c in &colours {
            for r in SCAN_REVISIONS.chars() {
                for m in scan_markets(model) {
                    out.push(format!("{prefix}{c}{r}{m}"));
                }
            }
        }
    }
    out
}

/// Samsung's placeholder for every colour of these codes (one, if none), for a
/// model Samsung told us about before
fn placeholder(model: &str, saved: &[String], name: Option<&str>) -> Colours {
    let product = |code: &str| Product {
        model_code: code.to_string(),
        marketing_name: name.unwrap_or(model).to_string(),
        images: vec![Image { size: PLACEHOLDER_SIZE, download: PLACEHOLDER_FILE.to_string(), public: false }],
        codes: vec![code.to_string()],
    };
    let mut c = Colours::new();
    for code in saved {
        if let Some(colour) = retail_colour(code) {
            c.entry(colour).or_insert_with(|| product(code));
        }
    }
    if c.is_empty() && name.is_some() {
        c.insert(NO_COLOUR.to_string(), product(model));
    }
    c
}

fn market_rank(code: &str) -> usize {
    MARKETS.iter().position(|m| code.ends_with(m)).unwrap_or(MARKETS.len())
}

impl Samsung {
    pub fn new() -> Self {
        Self::with_proxy(None).expect("HTTP client")
    }

    /// Through this proxy (http://host:port) instead of the system's (HTTPS_PROXY)
    pub fn with_proxy(proxy: Option<&str>) -> Result<Self> {
        let mut http = reqwest::Client::builder().timeout(Duration::from_secs(30));
        if let Some(p) = proxy {
            http = http.proxy(reqwest::Proxy::all(p).with_context(|| format!("proxy {p}"))?);
        }
        Ok(Samsung {
            http: http.build()?,
            session: Mutex::new(None),
            cache: Mutex::new(HashMap::new()),
            korea: Mutex::new(None),
            hd: Mutex::new(HashMap::new()),
            scans: Mutex::new(HashMap::new()),
            scan_lock: Mutex::new(()),
            api_pause: Mutex::new(None),
            api_events: Mutex::new(Vec::new()),
        })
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

    /// A product API call. When Samsung stops answering (its rate limit drops our
    /// requests) or fails, the API is left alone for a while (LIMIT_PAUSE,
    /// ERROR_PAUSE), so lookups don't wait on it; the first call after that is the retry.
    async fn post(&self, path: &str, body: Value) -> Result<Value> {
        if let Some(p) = self.api_pause().await {
            if Instant::now() < p.next_try {
                bail!("product lookup skipped: {}", p.describe());
            }
        }
        let (failure, err) = match tokio::time::timeout(API_TIMEOUT, self.request(path, Some(&body))).await {
            Err(_) => (Failure::Limited, anyhow::anyhow!("product lookup failed: no answer in {}s", API_TIMEOUT.as_secs())),
            Ok(Err(e)) => {
                // a dropped or timed-out connection, or a refused registration
                let net = e.chain().any(|c| c.downcast_ref::<reqwest::Error>().is_some_and(|r| r.is_timeout() || r.is_connect() || r.is_request()));
                let refused = format!("{e:#}").contains("registration failed") || format!("{e:#}").contains("discovery failed");
                (if net || refused { Failure::Limited } else { Failure::Server }, e)
            }
            Ok(Ok(r)) if r.status().is_success() => {
                let j: Value = r.json().await?;
                self.api_ok().await;
                return Ok(j);
            }
            Ok(Ok(r)) => {
                let st = r.status();
                let failure = if st == reqwest::StatusCode::TOO_MANY_REQUESTS {
                    Failure::Limited
                } else if st.is_server_error() {
                    Failure::Server
                } else {
                    Failure::Request
                };
                (failure, anyhow::anyhow!("product lookup failed ({st}: {})", why(&r.text().await.unwrap_or_default())))
            }
        };
        self.api_failed(failure, &format!("{err:#}")).await;
        Err(err)
    }

    /// The product API answered: a pause ends
    async fn api_ok(&self) {
        if let Some(p) = self.api_pause.lock().await.take() {
            log::info!("product API back after {} min", p.since.elapsed().as_secs() / 60);
            if p.limited {
                self.api_events.lock().await.push(ApiEvent::Back(p.since.elapsed()));
            }
        }
    }

    async fn api_failed(&self, failure: Failure, why: &str) {
        let limited = match failure {
            Failure::Request => {
                log::warn!("{why}");
                return;
            }
            Failure::Limited => true,
            Failure::Server => false,
        };
        let mut pause = self.api_pause.lock().await;
        let now = Instant::now();
        let strikes = pause.as_ref().map_or(0, |p| p.strikes) + 1;
        let wait = if limited {
            Duration::from_secs(60 * LIMIT_PAUSE[(strikes - 1).min(LIMIT_PAUSE.len() - 1)])
        } else {
            ERROR_PAUSE
        };
        let was_limited = pause.as_ref().is_some_and(|p| p.limited);
        log::warn!("{why}: product API left alone for {} min (failure {strikes} in a row)", wait.as_secs() / 60);
        *pause = Some(ApiPause {
            since: pause.as_ref().map_or(now, |p| p.since),
            next_try: now + wait,
            strikes,
            limited: limited || was_limited,
            why: why.to_string(),
        });
        if limited && !was_limited {
            self.api_events.lock().await.push(ApiEvent::Limited(why.to_string()));
        }
    }

    /// Whether the product API is being left alone, and until when
    pub async fn api_pause(&self) -> Option<ApiPause> {
        self.api_pause.lock().await.clone()
    }

    /// Rate limit started or ended since the last call
    pub async fn take_api_events(&self) -> Vec<ApiEvent> {
        std::mem::take(&mut *self.api_events.lock().await)
    }

    /// One small request to see whether the product API answers again: when its
    /// pause is over, or at once with `now` (an admin asking). true if it answers.
    pub async fn probe_api(&self, now: bool) -> bool {
        {
            let mut pause = self.api_pause.lock().await;
            match pause.as_mut() {
                None => return true,
                Some(p) if now => p.next_try = Instant::now(),
                Some(p) if Instant::now() < p.next_try => return false,
                Some(_) => {}
            }
        }
        self.post("/pki/v1/products/fetch", json!({"modelCodes": ["SM-S928B"]})).await.is_ok()
    }

    /// GET from one of Samsung's public servers, as text
    async fn public_get(&self, rq: reqwest::RequestBuilder) -> Result<(reqwest::StatusCode, String)> {
        let r = rq.header("User-Agent", PUBLIC_UA).send().await?;
        let st = r.status();
        Ok((st, r.text().await.unwrap_or_default()))
    }

    /// Retail codes of a model that one support storefront lists
    async fn search(&self, model: &str, site: &str) -> Result<Vec<String>> {
        let prefixes = retail_prefixes(model);
        let laptop = laptop_model(model).is_some_and(|b| b == model);
        let prefix = model.strip_suffix('1').filter(|_| model.ends_with("U1")).unwrap_or(model);
        let mut codes: Vec<String> = Vec::new();
        let keep = |code: &str, codes: &mut Vec<String>| {
            let ok = if laptop { is_laptop_code(model, code) } else { is_retail_code(&prefixes, code) };
            if ok && !codes.iter().any(|c| c == code) {
                codes.push(code.to_string());
            }
        };
        match site {
            "us" => {
                let q = [("input", model), ("experienceKey", "samsung-support-answers"), ("v", "20220511"),
                         ("version", "PRODUCTION"), ("locale", "en"), ("source", "STANDARD")];
                let (st, body) = self.public_get(self.http.get(US_SUPPORT).query(&q)).await?;
                if !st.is_success() {
                    bail!("US support search: {st}");
                }
                let j: Value = serde_json::from_str(&body)?;
                for module in j["response"]["modules"].as_array().into_iter().flatten() {
                    for result in module["results"].as_array().into_iter().flatten() {
                        let d = &result["data"];
                        for list in [&d["c_affiliatedModelSKUs"], &d["c_compatibleModels"]] {
                            for c in list.as_array().into_iter().flatten().filter_map(Value::as_str) {
                                keep(c, &mut codes);
                            }
                        }
                        if let Some(c) = d["sku"].as_str() {
                            keep(c, &mut codes);
                        }
                    }
                }
            }
            "sec" => {
                let form = [("query", model), ("clientCode", "b2c"), ("countryCode", "sec"), ("storeID", "1"), ("clientName", "scom")];
                let rq = self.http.post(KOREA_SUPPORT).form(&form)
                    .header("Origin", "https://www.samsung.com")
                    .header("Referer", "https://www.samsung.com/sec/support/");
                let (st, body) = self.public_get(rq).await?;
                if !st.is_success() {
                    bail!("Korean support search: {st}");
                }
                let j: Value = serde_json::from_str(&body)?;
                let rows = j["response"]["resultData"]["suggestedSupportSearches"]["results"].as_array().cloned().unwrap_or_default();
                for r in &rows {
                    if let Some(c) = r["SuppModelCode"].as_str() {
                        keep(c, &mut codes);
                    }
                }
                // five rows is all it answers: the rest from the sitemap
                if rows.len() >= 5 || codes.is_empty() {
                    match self.korea_sitemap().await {
                        Ok(all) => all.iter().for_each(|c| keep(c, &mut codes)),
                        Err(e) => log::debug!("Korean sitemap: {e:#}"),
                    }
                }
            }
            _ => {
                let mut start = 0usize;
                let mut seen = std::collections::HashSet::new();
                for _ in 0..SEARCH_PAGES {
                    let s = if start == 0 { String::new() } else { start.to_string() };
                    let q = [("siteCd", site), ("suggestionValue", prefix), ("stage", "front"), ("start", s.as_str())];
                    let (st, body) = self.public_get(self.http.get(SUPPORT).query(&q)).await?;
                    if !st.is_success() {
                        bail!("support search {site}: {st}");
                    }
                    let j: Value = serde_json::from_str(&body)?;
                    let blocks = j["response"]["resultData"]["resultList"].as_array().cloned().unwrap_or_default();
                    let rows: Vec<&Value> = blocks.iter().flat_map(|b| b["contentList"].as_array().into_iter().flatten()).collect();
                    let mut new = false;
                    for row in &rows {
                        let c = row["modelCode"].as_str().unwrap_or("");
                        new |= seen.insert(c.to_string());
                        keep(c, &mut codes);
                    }
                    start += rows.len();
                    let total = blocks.iter().filter_map(|b| b["resultCount"].as_u64().or(b["resultCount"].as_str()?.parse().ok())).max().unwrap_or(0);
                    if !new || rows.is_empty() || (rows.len() < 100 && start as u64 >= total) {
                        break;
                    }
                }
            }
        }
        Ok(codes)
    }

    /// Every code in Samsung Korea's support sitemap (4.5 MB, gzip on the wire), kept a day
    async fn korea_sitemap(&self) -> Result<Vec<String>> {
        let mut k = self.korea.lock().await;
        if let Some((at, codes)) = k.as_ref() {
            if at.elapsed() < SITEMAP_TTL {
                return Ok(codes.clone());
            }
        }
        let (st, xml) = self.public_get(self.http.get(KOREA_SITEMAP)).await?;
        if !st.is_success() {
            bail!("{st}");
        }
        let codes = sitemap_codes(&xml);
        *k = Some((Instant::now(), codes.clone()));
        Ok(codes)
    }

    /// The model's retail codes from the first storefront that lists any
    async fn retail_codes(&self, model: &str) -> Vec<String> {
        for site in storefronts(model) {
            match self.search(model, site).await {
                Ok(codes) if !codes.is_empty() => return codes,
                Ok(_) => {}
                Err(e) => log::debug!("support search {model} on {site}: {e:#}"),
            }
        }
        Vec::new()
    }

    /// The public store's product for a full product code or a bare model, with
    /// its colour; the 330x330 image's size from a HEAD request (the JSON has none)
    async fn store_product(&self, code: &str) -> Result<Option<(String, Product)>> {
        let (st, body) = self.public_get(self.http.get(format!("{STORE}{}.json", code.replace('/', "%2F")))).await?;
        if st == reqwest::StatusCode::NOT_FOUND || st == reqwest::StatusCode::FORBIDDEN {
            return Ok(None); // S3 answers a missing key with either
        }
        if !st.is_success() {
            bail!("Samsung's product store answered {st}");
        }
        let j: Value = serde_json::from_str(&body)?;
        let mut images: Vec<(u64, Image)> = j["images"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|i| {
                let url = i["url"].as_str()?;
                let width = i["resolution"].as_str()?.split('x').next()?.parse().ok()?;
                Some((width, Image { size: 0, download: url.to_string(), public: true }))
            })
            .collect();
        if images.is_empty() {
            return Ok(None);
        }
        images.sort_by_key(|(w, _)| std::cmp::Reverse(*w));
        let largest = &mut images[0].1;
        let head = self.http.head(&largest.download).header("User-Agent", PUBLIC_UA).send().await?;
        if !head.status().is_success() {
            return Ok(None);
        }
        largest.size = head
            .headers()
            .get(reqwest::header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok()?.parse().ok())
            .unwrap_or(1);
        let model_code = j["modelCode"].as_str().unwrap_or(code).to_string();
        let colour = if model_code.starts_with("SM-") { retail_colour(&model_code) } else { None };
        Ok(Some((
            colour.unwrap_or_else(|| NO_COLOUR.to_string()),
            Product {
                marketing_name: j["marketingName"].as_str().unwrap_or("").to_string(),
                model_code,
                images: images.into_iter().map(|(_, i)| i).collect(),
                codes: Vec::new(),
            },
        )))
    }

    /// The colour scan on the public store: which of the model's possible retail
    /// codes (scan_codes: some 8000, or a few dozen for its known colours) the
    /// store keeps, by HEAD requests. Kept a day, one scan at a time.
    async fn store_scan(&self, model: &str, known: &[String]) -> Vec<String> {
        use futures::StreamExt;
        let _one = self.scan_lock.lock().await;
        if let Some((at, codes)) = self.scans.lock().await.get(model) {
            if at.elapsed() < SCAN_TTL {
                return codes.clone();
            }
        }
        let t = Instant::now();
        let codes = scan_codes(model, known);
        let tried = codes.len();
        let results: Vec<(String, Option<bool>)> = futures::stream::iter(codes)
            .map(|code| async move {
                let url = format!("{STORE}{code}.json");
                let mut answer = None;
                for _ in 0..2 {
                    match self.http.head(&url).header("User-Agent", PUBLIC_UA).send().await {
                        Ok(r) if r.status().is_success() => answer = Some(true),
                        Ok(r) if matches!(r.status().as_u16(), 403 | 404) => answer = Some(false),
                        _ => continue,
                    }
                    break;
                }
                (code, answer)
            })
            .buffer_unordered(SCAN_PARALLEL)
            .collect()
            .await;
        let failed = results.iter().filter(|(_, a)| a.is_none()).count();
        let mut found: Vec<String> = results.into_iter().filter(|(_, a)| *a == Some(true)).map(|(c, _)| c).collect();
        found.sort();
        log::info!(
            "store colour scan {model}: {} of {tried} codes in {:.1}s{}",
            found.len(),
            t.elapsed().as_secs_f32(),
            if failed > 0 { format!(", {failed} unanswered") } else { String::new() }
        );
        // a scan Samsung half answered is not kept
        if !found.is_empty() || failed * 20 < tried {
            let mut scans = self.scans.lock().await;
            if scans.len() > 500 {
                scans.clear();
            }
            scans.insert(model.to_string(), (Instant::now(), found.clone()));
        }
        found
    }

    /// The model's default product (no colour variants known), through the product API
    async fn default_colour(&self, model: &str) -> Result<Colours> {
        self.by_code(model).await
    }

    /// The product with this full product code, through the product API. Galaxy
    /// Books, SmartTags, TVs and appliances are known only this way, one colour per code.
    async fn by_code(&self, code: &str) -> Result<Colours> {
        let j = self.post("/pki/v1/products/fetch", json!({"modelCodes": [code]})).await?;
        let p = j["products"].as_array().and_then(|ps| ps.iter().find(|p| p["modelCode"] == code));
        Ok(p.and_then(|p| parse_product(p).map(|pr| Colours::from([(colour_of(p), pr)]))).unwrap_or_default())
    }

    /// Which of these model numbers Samsung knows, with what its default product
    /// shows: API_BATCH codes per request, FIND_PARALLEL requests at a time
    pub async fn find(&self, models: &[String]) -> Result<BTreeMap<String, Found>> {
        self.find_progress(models, None).await
    }

    /// find, keeping `progress` up to date as it goes (for a live message)
    pub async fn find_progress(&self, models: &[String], progress: Option<&std::sync::Mutex<FindProgress>>) -> Result<BTreeMap<String, Found>> {
        let mut out = BTreeMap::new();
        if let Some(p) = progress {
            p.lock().unwrap_or_else(|e| e.into_inner()).total = models.len().div_ceil(API_BATCH);
        }
        for (n, chunk) in models.chunks(API_BATCH).enumerate() {
            if n > 0 {
                tokio::time::sleep(FIND_GAP).await;
            }
            // stops at the first failure: a rate limit would fail every other request too
            let j = self.post("/pki/v1/products/fetch", json!({"modelCodes": chunk})).await?;
            // codes Samsung doesn't know are left out of the answer
            for p in j["products"].as_array().into_iter().flatten() {
                let Some(m) = p["modelCode"].as_str() else { continue };
                let largest = parse_product(p).and_then(|pr| pr.largest().cloned());
                out.insert(
                    m.to_string(),
                    Found {
                        name: p["marketingName"].as_str().unwrap_or(m).to_string(),
                        images: match largest {
                            None => FoundImages::None,
                            Some(i) if i.is_placeholder() => FoundImages::Placeholder,
                            Some(_) => FoundImages::Real,
                        },
                    },
                );
            }
            if let Some(p) = progress {
                let mut p = p.lock().unwrap_or_else(|e| e.into_inner());
                p.done = n + 1;
                p.found = out.clone();
            }
        }
        Ok(out)
    }

    /// The products with these full product codes (API_BATCH per request), by colour, through the product API
    async fn by_codes(&self, codes: &[String]) -> Result<Colours> {
        let mut found = Colours::new();
        for chunk in codes.chunks(API_BATCH) {
            let j = self.post("/pki/v1/products/fetch", json!({"modelCodes": chunk})).await?;
            for p in j["products"].as_array().into_iter().flatten() {
                if let Some(pr) = parse_product(p) {
                    found.entry(colour_of(p)).or_insert(pr);
                }
            }
        }
        Ok(found)
    }

    /// The store's product for the first of a colour's codes it keeps
    async fn store_colour(&self, colour: &str, candidates: &[String]) -> (String, Option<Product>) {
        for code in candidates.iter().take(STORE_TRIES) {
            match self.store_product(code).await {
                Ok(Some((_, p))) => return (colour.to_string(), Some(p)),
                Ok(None) => {}
                Err(e) => log::debug!("store {code}: {e:#}"), // a hiccup: the next code
            }
        }
        (colour.to_string(), None)
    }

    /// One product per colour of these retail codes: each colour from the public
    /// store (its codes in the likeliest markets first, `exact` before all), and
    /// the colours the store lacks with one product API request for their codes
    async fn resolve(&self, codes: &[String], exact: &str) -> Colours {
        let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for code in codes {
            if let Some(c) = retail_colour(code) {
                let g = groups.entry(c).or_default();
                if !g.contains(code) {
                    g.push(code.clone());
                }
            }
        }
        for g in groups.values_mut() {
            g.sort_by_key(|c| (c != exact, market_rank(c), c.clone()));
        }
        // four colours at a time, each one code after another until the store has it
        let groups_ref = &groups;
        let entries: Vec<(&String, &Vec<String>)> = groups_ref.iter().collect();
        let mut tried: Vec<(String, Option<Product>)> = Vec::new();
        for batch in entries.chunks(4) {
            tried.extend(futures::future::join_all(batch.iter().map(|(colour, candidates)| self.store_colour(colour, candidates))).await);
        }
        let mut found = Colours::new();
        let mut missing = Vec::new();
        for (colour, p) in tried {
            match p {
                Some(mut p) => {
                    p.codes = groups[&colour].clone();
                    found.insert(colour, p);
                }
                None => missing.extend(groups[&colour].iter().cloned()),
            }
        }
        if !missing.is_empty() {
            missing.truncate(100);
            match self.by_codes(&missing).await {
                Ok(extra) => {
                    for (colour, mut p) in extra {
                        p.codes = groups.get(&colour).cloned().unwrap_or_default();
                        found.entry(colour).or_insert(p);
                    }
                }
                Err(e) => log::warn!("product API for {} codes: {e:#}", missing.len()),
            }
        }
        found
    }

    /// `saved`: product codes of colours seen before, kept for colours a
    /// storefront no longer lists; `name`: the marketing name Samsung gave the
    /// model before (device finder). Either lets the placeholder stand in.
    async fn lookup(&self, model: &str, saved: &[String], name: Option<&str>) -> Result<Colours> {
        if !model.starts_with("SM-") {
            // Galaxy Book, SmartTag, TV, appliance: one full product code, one colour
            if let Some((c, p)) = self.store_product(model).await? {
                return Ok(Colours::from([(c, p)]));
            }
            // a Galaxy Book by its bare model (NP750XQA), or by a code the store
            // lacks: the model's full codes from the support search, then the store
            if let Some(base) = laptop_model(model) {
                for code in self.retail_codes(base).await.iter().filter(|c| c.as_str() != model).take(STORE_TRIES) {
                    if let Ok(Some((c, p))) = self.store_product(code).await {
                        return Ok(Colours::from([(c, p)]));
                    }
                }
            }
            // the product API last; when it fails, that only means it found nothing
            match self.by_code(model).await {
                Ok(c) if !c.is_empty() => return Ok(c),
                Ok(_) => {}
                Err(e) => {
                    log::debug!("product API {model}: {e:#}");
                    return Ok(Colours::new());
                }
            }
            return Ok(self.default_colour(model).await.unwrap_or_default());
        }
        // a full product code (SM-S918BZKWXSP) is one colour of its model (SM-S918B)
        let base = colour_in_code(model).map_or(model, |_| &model[..model.len() - 6]);
        let mut codes = self.retail_codes(base).await;
        if base != model {
            codes.push(model.to_string());
        }
        codes.extend(saved.iter().filter(|s| !codes.contains(s)).cloned().collect::<Vec<_>>());
        let found = self.resolve(&codes, model).await;
        if !found.is_empty() {
            return Ok(found);
        }
        // no retail code anywhere yet (an unreleased model): its default product
        match self.store_product(base).await {
            Ok(Some((c, p))) => return Ok(Colours::from([(c, p)])),
            Ok(None) => {}
            Err(e) => log::debug!("store {base}: {e:#}"),
        }
        // the product API's default product (one colour; its colour scan needs a
        // system app's token now, so the colours come from the store scan below)
        let default = match self.default_colour(base).await {
            Ok(c) => c,
            Err(e) => {
                log::debug!("product API {base}: {e:#}");
                Colours::new()
            }
        };
        // the colour scan, on the public store: only the colours written down
        // for the model (saved), all of them for a model never seen
        let mut known: Vec<String> = codes.iter().filter_map(|c| retail_colour(c)).collect();
        known.sort();
        known.dedup();
        let scanned: Vec<String> = self.store_scan(base, &known).await.into_iter().filter(|c| !codes.contains(c)).collect();
        if !scanned.is_empty() {
            let mut all = scanned;
            all.extend(codes.iter().cloned());
            let found = self.resolve(&all, model).await;
            if !found.is_empty() {
                return Ok(found);
            }
        }
        // a model Samsung told us about before, with nothing to show now: its placeholder
        let c = placeholder(base, saved, name);
        if !c.is_empty() {
            log::info!("{model}: Samsung's placeholder ({} colours)", c.len());
            return Ok(c);
        }
        if !default.is_empty() {
            return Ok(default);
        }
        if base != model {
            if let Ok(c) = self.by_code(model).await {
                if !c.is_empty() {
                    return Ok(c);
                }
            }
        }
        Ok(Colours::new())
    }

    /// Colours of a model; `fresh` skips the cache (the watcher); `saved`, `name` as for lookup
    pub async fn colours(&self, model: &str, fresh: bool, saved: &[String], name: Option<&str>) -> Result<Colours> {
        if !fresh {
            if let Some((at, c)) = self.cache.lock().await.get(model) {
                if at.elapsed() < LOOKUP_TTL {
                    return Ok(c.clone());
                }
            }
        }
        let c = self.lookup(model, saved, name).await?;
        let mut cache = self.cache.lock().await;
        if cache.len() > 500 {
            cache.clear();
        }
        cache.insert(model.to_string(), (Instant::now(), c.clone()));
        Ok(c)
    }

    /// The colour's full-resolution image (1920x1280 PNG) from the shop gallery its
    /// support page shows: its codes in the likeliest markets first, a few pages at most
    pub async fn hd_url(&self, p: &Product) -> Option<String> {
        if !p.model_code.starts_with("SM-") {
            return None;
        }
        if let Some((at, url)) = self.hd.lock().await.get(&p.model_code) {
            if at.elapsed() < HD_TTL {
                return url.clone();
            }
        }
        let mut codes: Vec<&String> = p.codes.iter().chain(std::iter::once(&p.model_code)).collect();
        codes.sort_by_key(|c| (c.as_str() != p.model_code, market_rank(c), c.as_str()));
        codes.dedup();
        let pages: Vec<(&String, &str)> = codes.iter().flat_map(|c| shop_sites(c).iter().map(move |s| (*c, *s))).take(HD_TRIES).collect();
        let mut found = None;
        let mut failed = false;
        for (code, site) in pages {
            let url = format!("https://www.samsung.com/{site}/support/model/{code}/");
            match self.http.get(&url).header("User-Agent", PAGE_UA).send().await {
                Ok(r) if r.status().is_success() => {
                    if let Some(img) = gallery_image(&r.text().await.unwrap_or_default(), code) {
                        found = Some(img);
                        break;
                    }
                }
                Ok(r) if r.status() == reqwest::StatusCode::NOT_FOUND => {}
                Ok(r) => {
                    log::debug!("support page {code} on {site}: {}", r.status());
                    failed = true;
                }
                Err(e) => {
                    log::debug!("support page {code} on {site}: {e:#}");
                    failed = true;
                }
            }
        }
        // a hiccup is asked again next time; "there is none" is kept a day
        if found.is_some() || !failed {
            let mut hd = self.hd.lock().await;
            if hd.len() > 2000 {
                hd.clear();
            }
            hd.insert(p.model_code.clone(), (Instant::now(), found.clone()));
        }
        found
    }

    /// The best image of a colour: (PNG, key naming it). Full resolution where
    /// Samsung's shop has it, else the store's (or product API's) largest.
    pub async fn best_png(&self, p: &Product) -> Result<Option<(Vec<u8>, String)>> {
        if let Some(url) = self.hd_url(p).await {
            match self.download_hd(&url).await {
                Ok(png) => return Ok(Some((png, url))),
                Err(e) => log::warn!("full-resolution image {}: {e:#}", p.model_code),
            }
        }
        match p.largest() {
            Some(img) => Ok(Some((self.download(img).await?, format!("{}|{}", img.download, img.size)))),
            None => Ok(None),
        }
    }

    /// The key best_png would name the image with, without downloading it
    pub async fn best_key(&self, p: &Product) -> Option<String> {
        match self.hd_url(p).await {
            Some(url) => Some(url),
            None => p.largest().map(|img| format!("{}|{}", img.download, img.size)),
        }
    }

    async fn download_hd(&self, url: &str) -> Result<Vec<u8>> {
        if !url.starts_with(IMAGES) {
            bail!("not Samsung's image server");
        }
        let r = self.http.get(url).header("User-Agent", PAGE_UA).send().await?;
        if !r.status().is_success() {
            bail!("{}", r.status());
        }
        let b = r.bytes().await?.to_vec();
        if !b.starts_with(b"\x89PNG") {
            bail!("not a PNG");
        }
        Ok(b)
    }

    /// An image file (PNG): from the public store, or from the product API with the token
    pub async fn download(&self, image: &Image) -> Result<Vec<u8>> {
        if image.is_placeholder() {
            return Ok(PLACEHOLDER_PNG.to_vec());
        }
        let r = if image.public {
            if !image.download.starts_with("https://resources.samsungosp.com/") {
                bail!("Samsung's product store pointed somewhere else");
            }
            self.http.get(&image.download).header("User-Agent", PUBLIC_UA).send().await?
        } else {
            self.request(&image.download, None).await?
        };
        if !r.status().is_success() {
            let st = r.status();
            bail!("image download failed ({st}: {})", why(&r.text().await.unwrap_or_default()));
        }
        Ok(r.bytes().await?.to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retail_codes() {
        let p = retail_prefixes("SM-T970");
        assert!(is_retail_code(&p, "SM-T970NDBAEUB"));
        assert!(is_retail_code(&p, "SM-T970ZKAEUB1") == false);
        assert!(is_retail_code(&retail_prefixes("SM-S928U1"), "SM-S928UZKAXAA"));
        assert!(!is_retail_code(&retail_prefixes("SM-S928B"), "SM-S928BZKGEUBX"));
        assert_eq!(retail_colour("SM-S928BZKGEUB").as_deref(), Some("ZK"));
        assert_eq!(retail_colour("SM-T970NDBAEUB").as_deref(), Some("DB"));
        assert_eq!(retail_colour("SM-S928BZT4EUB").as_deref(), Some("ZT"));
        let xml = "<loc>https://www.samsung.com/sec/support/model/SM-S928NZKEKOO/</loc><loc>https://www.samsung.com/sec/support/model.sm-s928nlbekoo</loc>";
        assert_eq!(sitemap_codes(xml), ["SM-S928NLBEKOO", "SM-S928NZKEKOO"]);
    }

    #[test]
    fn laptops() {
        assert_eq!(laptop_model("NP750XQA"), Some("NP750XQA"));
        assert_eq!(laptop_model("NP750XFG-KA1US"), Some("NP750XFG"));
        assert_eq!(laptop_model("EI-T5600BBEGEU"), None);
        assert_eq!(laptop_model("RF23A9771SR/AA"), None);
        assert_eq!(laptop_model("QE55Q80CATXXU"), None);
        assert!(is_laptop_code("NP750XQA", "NP750XQA-KB1UK"));
        assert!(!is_laptop_code("NP750XQA", "NP750XQAKB1UK"));
    }

    #[test]
    fn gallery() {
        let html = r#"<img src="//images.samsung.com/is/image/samsung/p6pim/uk/2401/gallery/uk-galaxy-s24-ultra-491396-sm-s928bzkgeub-539463970?$330_330_JPG$">"#;
        assert_eq!(gallery_image(html, "SM-S928BZKGEUB").as_deref(),
                   Some("https://images.samsung.com/is/image/samsung/p6pim/uk/2401/gallery/uk-galaxy-s24-ultra-491396-sm-s928bzkgeub-539463970?fmt=png-alpha"));
        assert_eq!(gallery_image(html, "SM-S928BZTGEUB"), None);
        assert_eq!(shop_sites("SM-S928BZKGEUB"), &["uk", "de"]);
        assert!(shop_sites("SM-S928UZKAXAA").is_empty());
    }

    #[test]
    fn fallbacks() {
        let codes = scan_codes("SM-S958B", &[]);
        assert_eq!(codes.len(), 676 * SCAN_REVISIONS.len() * 2);
        assert!(codes.contains(&"SM-S958BZKAEUB".to_string()));
        let few = scan_codes("SM-S958B", &["LI".to_string(), "ZK".to_string()]);
        assert_eq!(few.len(), 2 * SCAN_REVISIONS.len() * 2);
        assert!(few.contains(&"SM-S958BLIAEUB".to_string()) && few.contains(&"SM-S958BZKFINS".to_string()));
        assert_eq!(scan_codes("SM-X310", &[]).len(), 2 * 676 * SCAN_REVISIONS.len() * 2); // SM-X310 and SM-X310N
        assert!(scan_codes("SM-S928U1", &[]).iter().all(|c| c.starts_with("SM-S928U") && c.ends_with("XAA") && c.len() == 14));
        assert_eq!(scan_markets("SM-S958N"), &["KOO"]);

        let saved = ["SM-S958NZKAKOC".to_string(), "SM-S958NLIAKOC".to_string()];
        let c = placeholder("SM-S958B", &saved, Some("Galaxy S27 Ultra"));
        assert_eq!(c.keys().collect::<Vec<_>>(), ["LI", "ZK"]);
        assert_eq!(c["ZK"].marketing_name, "Galaxy S27 Ultra");
        assert!(c["ZK"].largest().unwrap().is_placeholder());
        assert!(looks_generic(&c.values().map(|p| p.largest().unwrap().size).collect::<Vec<_>>()));
        assert_eq!(placeholder("SM-S958B", &[], Some("Galaxy S27 Ultra")).keys().collect::<Vec<_>>(), [NO_COLOUR]);
        assert!(placeholder("SM-S958B", &[], None).is_empty());
        assert!(PLACEHOLDER_PNG.starts_with(b"\x89PNG"));
    }

    #[test]
    fn storefront_choice() {
        assert_eq!(storefronts("SM-S9280"), &["cn", "hk"]);
        assert_eq!(storefronts("SM-S928N"), &["sec"]);
        assert_eq!(storefronts("SM-S928U1"), &["us"]);
        assert_eq!(storefronts("SM-T970"), &["uk", "de", "in"]);
        assert_eq!(storefronts("SM-R930"), &["uk", "de", "in"]);
    }

    /// The fallbacks for an unreleased model: cargo test live_fallback -- --ignored --nocapture
    #[tokio::test]
    #[ignore]
    async fn live_fallback() {
        let _ = env_logger::builder().is_test(true).format_timestamp_millis().try_init();
        let s = Samsung::new();
        let saved: Vec<String> = ["LI", "ZB", "ZK", "ZV", "ZW"].iter().map(|c| format!("SM-S958N{c}AKOC")).collect();
        let t = std::time::Instant::now();
        let c = s.lookup("SM-S958B", &saved, Some("Galaxy S27 Ultra")).await.unwrap();
        println!("SM-S958B {:?} {:?}", t.elapsed(), c.iter().map(|(k, p)| format!("{k}:{}:{}", p.model_code, p.largest().unwrap().download)).collect::<Vec<_>>());
        assert!(c.values().all(|p| p.largest().unwrap().is_placeholder()));
        let png = s.download(c["ZK"].largest().unwrap()).await.unwrap();
        assert!(png.starts_with(b"\x89PNG"));
        // a model with real images in the store but nothing saved: the full colour scan
        let t = std::time::Instant::now();
        let found = s.store_scan("SM-S948B", &[]).await;
        println!("SM-S948B scan {:?} {found:?}", t.elapsed());
        assert!(found.contains(&"SM-S948BZKDEUB".to_string()));
    }

    /// Asks Samsung: cargo test -- --ignored --nocapture
    #[tokio::test]
    #[ignore]
    async fn live() {
        let s = Samsung::new();
        for m in ["SM-S928B", "SM-T970", "SM-S928N", "SM-S9280", "SM-S928U1", "SM-R930", "SM-S918BZKWXSP", "EI-T5600BBEGEU", "RF23A9771SR/AA", "NP750XQA", "NP960XFG", "NP750XFG-KA1US", "NP960XGK-KG1US", "SM-S958B"] {
            let t = std::time::Instant::now();
            let c = match s.lookup(m, &[], None).await {
                Ok(c) => c,
                Err(e) => {
                    println!("{m} {:?} {e:#}", t.elapsed());
                    continue;
                }
            };
            let list: Vec<String> = c.iter().map(|(k, p)| format!("{k}:{}:{}:{}", p.model_code, p.largest().map_or(0, |i| i.size), if p.largest().is_some_and(|i| i.public) { "store" } else { "api" })).collect();
            println!("{m} {:?} {list:?}", t.elapsed());
        }
        for m in ["SM-S938B", "SM-A566B", "SM-T970", "SM-R960"] {
            let c = s.lookup(m, &[], None).await.unwrap();
            for (k, p) in &c {
                println!("{m} {k} hd: {:?}", s.hd_url(p).await);
            }
        }
        let c = s.lookup("SM-T970", &[], None).await.unwrap();
        let png = s.download(c.values().next().unwrap().largest().unwrap()).await.unwrap();
        assert!(png.starts_with(b"\x89PNG"));
    }
}

