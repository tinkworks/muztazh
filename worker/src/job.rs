//! Tokens for the jobs of GitHub Actions, so that no repository keeps one. GitHub signs a proof of which repository a job
//! is of. A job sends it here once, and gets a token that is good for as long as a job may take. The Worker keeps no
//! list of these: a token says whose it is and until when, and is signed with a key that no one but the Worker ever has.

use std::cell::{Cell, RefCell};

use js_sys::{Array, Uint8Array};
use muztazh_tokens::{Tokens, base64, date, hex, is_name, is_sha256};
use serde::Deserialize;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;
use web_sys::{Request, Response, console};

use crate::answer::text;
use crate::cloudflare::{CryptoKey, Env, import_key, now, object, random, sign, verify, within};
use crate::fail::Fail;
use crate::upstream::{self, Known, body};

/// Where a job sends its proof.
pub(crate) const PATH: &str = "/token";
/// The name of the Durable Object that has the keys these tokens are signed with.
pub(crate) const KEYS: &str = "/job-keys";
/// Who signs the proofs, unless `GITHUB_PROOFS` says otherwise, as in tests.
const ISSUER: &str = "https://token.actions.githubusercontent.com";
/// Seconds a token is good: a job on GitHub's runners has 6 hours.
const LIFE: u64 = 6 * 3600;
/// Seconds that GitHub's clock may be off.
const SKEW: u64 = 60;
/// Milliseconds GitHub's keys are used without asking for them again, at least that long if a proof names another, and how
/// long nobody asks after GitHub gave none.
const FRESH: f64 = 600_000.0;
const SOONEST: f64 = 30_000.0;
const AFTER_FAILURE: f64 = 2_000.0;
/// Milliseconds they and the Worker's own key may take, and bytes.
const WAIT: u32 = 3_000;
const MAX_KEYS: u32 = 1 << 20;
/// Seconds the token is good that an issuer asks for: at least, if it doesn't say, and at most.
const ASKED: [u64; 3] = [60, 900, 3600];
/// The first word of a refusal that isn't about a version. Programs look for it, as mek does: it stays as it is.
pub(crate) const REFUSED: &str = "muztazh-refused:";
/// Between an issuer's name and its job's repository in a token. No name has one.
const OF: char = '+';
/// The first part is for programs that look for secrets in text.
const PREFIX: &str = "mzj_";

thread_local! {
    /// GitHub's keys by their names, and when they were asked for.
    static GITHUBS: RefCell<(f64, Vec<(String, CryptoKey)>)> = const { RefCell::new((f64::NEG_INFINITY, Vec::new())) };
    /// When it last gave none.
    static FAILED: Cell<f64> = const { Cell::new(f64::NEG_INFINITY) };
    /// The Worker's own, by the day on which their tokens end.
    static OURS: RefCell<Vec<(u64, CryptoKey)>> = const { RefCell::new(Vec::new()) };
}

/// What GitHub says about a job.
#[derive(Deserialize)]
struct Claims {
    iss: String,
    aud: String,
    exp: u64,
    #[serde(default)]
    nbf: u64,
    repository: String,
    repository_owner_id: String,
}

#[derive(Deserialize)]
struct Head {
    alg: String,
    kid: String,
}

/// A proof that is for here and for now, if its signature is GitHub's.
#[derive(Debug, PartialEq, Eq)]
struct Proof<'a> {
    signed: &'a str,
    signature: Vec<u8>,
    key: String,
    repository: String,
    owner: u64,
}

impl Proof<'_> {
    /// `now`: seconds since 1970.
    fn read<'a>(proof: &'a str, issuer: &str, audience: &str, now: u64) -> Result<Proof<'a>, &'static str> {
        let broken = "that is no proof from GitHub";
        let (signed, signature) = proof.rsplit_once('.').ok_or(broken)?;
        let (head, claims) = signed.split_once('.').ok_or(broken)?;
        let part = |text: &str| base64_url(text).ok_or(broken);
        let head: Head = serde_json::from_slice(&part(head)?).map_err(|_| broken)?;
        let claims: Claims = serde_json::from_slice(&part(claims)?).map_err(|_| broken)?;
        if head.alg != "RS256" || claims.iss != issuer {
            return Err(broken);
        }
        if claims.aud != audience {
            return Err("the proof from GitHub is for another address");
        }
        if now >= claims.exp.saturating_add(SKEW) || claims.nbf > now.saturating_add(SKEW) {
            return Err("the proof from GitHub isn't good now");
        }
        if !is_name(&claims.repository) {
            return Err("the repository's name is too long");
        }
        let owner = claims.repository_owner_id.parse().map_err(|_| broken)?;
        Ok(Proof { signed, signature: part(signature)?, key: head.kid, repository: claims.repository, owner })
    }
}

fn base64_url(text: &str) -> Option<Vec<u8>> {
    let mut plain = text.replace('-', "+").replace('_', "/");
    // The other alphabet's own characters, or an end that this one leaves out.
    if text.contains(['+', '/', '=']) {
        return None;
    }
    plain.extend(std::iter::repeat_n('=', (4 - text.len() % 4) % 4));
    base64(&plain)
}

/// A new token for the job that this proof is about, or why it gets none. Nothing is said about the list of tokens to who
/// has no proof that GitHub signed. `Fail::Internal` is that nobody can say now whether the proof is good.
pub(crate) async fn exchange(proof: &str, tokens: &Tokens, origin: &str, env: &Env) -> Result<Result<Response, String>, Fail> {
    let issuer = env.base("GITHUB_PROOFS", ISSUER)?;
    let proof = match Proof::read(proof, &issuer, origin, seconds()) {
        Ok(proof) => proof,
        Err(why) => return Ok(Err(format!("{why}\n"))),
    };
    let is_githubs = match githubs(&issuer, &proof.key).await? {
        Some(key) => verify("RSASSA-PKCS1-v1_5", &key, &bytes(&proof.signature), &bytes(proof.signed.as_bytes())).await?.is_truthy(),
        None => false,
    };
    if !is_githubs {
        return Ok(Err("GitHub didn't sign that proof\n".to_owned()));
    }
    let Proof { repository, owner, .. } = proof;
    if !tokens.has_repository(&repository, Some(owner)) {
        let why = format!("the list of tokens has no line `github {owner} {repository}`\n");
        return Err(Fail::Refused(why.trim_end().to_owned()));
    }
    console::log_1(&format!("a token for a job of {repository}").into());
    Ok(Ok(new_token(LIFE, &repository, env).await?))
}

async fn new_token(life: u64, whose: &str, env: &Env) -> Result<Response, Fail> {
    let until = seconds() + life;
    let signed = format!("{until}_{whose}");
    let mac = sign("HMAC", &ours(date::of(until), env).await?, &bytes(signed.as_bytes())).await?;
    Ok(text(200, &format!("{PREFIX}{signed}_{}\n", hex(&Uint8Array::new(&mac).to_vec())))?)
}

/// What an issuer asks for: a token for one job, for its repository's crates.
#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Wanted {
    repository: String,
    #[serde(default = "usual")]
    seconds: u64,
}

fn usual() -> u64 {
    ASKED[1]
}

impl Wanted {
    fn read(text: &str) -> Result<Wanted, String> {
        let form = r#"the body isn't like {"repository":"owner/name","seconds":900}"#;
        // Without what is wrong in it: that isn't for a log.
        let wanted: Wanted = serde_json::from_str(text).map_err(|_| form.to_owned())?;
        if !is_name(&wanted.repository)
            || !wanted.repository.split_once('/').is_some_and(|(owner, of)| !owner.is_empty() && is_name(of) && !of.contains('/'))
        {
            return Err(form.to_owned());
        }
        if !(ASKED[0]..=ASKED[2]).contains(&wanted.seconds) {
            return Err(format!("a token is good for {} to {} seconds", ASKED[0], ASKED[2]));
        }
        Ok(wanted)
    }
}

/// A new token for a job of an issuer's, which knows whose job it is as GitHub does for its own.
pub(crate) async fn issue(issuer: &str, request: &Request, tokens: &Tokens, env: &Env) -> Result<Response, Fail> {
    let body = within(WAIT, JsFuture::from(request.text()?)).await?;
    let Some(body) = body else { return Ok(text(503, "the body didn't come\n")?) };
    let Wanted { repository, seconds } = match Wanted::read(&body?.as_string().unwrap_or_default()) {
        Ok(wanted) => wanted,
        Err(why) => return Ok(text(400, &format!("{why}\n"))?),
    };
    if !tokens.has_repository(&repository, None) {
        return Err(Fail::Refused(format!("{REFUSED} the list of tokens has no line for {repository}")));
    }
    console::log_1(&format!("a token for a job of {repository}, by {issuer}").into());
    let response = new_token(seconds, &format!("{issuer}{OF}{repository}"), env).await?;
    // For the issuer, so that it can say in time that somebody has to replace its own.
    if let Some(day) = tokens.issuers_last_day(issuer) {
        response.headers().set("x-issuer-until", &date::write(day))?;
    }
    Ok(response)
}

/// A token as `exchange` gives it out, if its signature is the Worker's.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Job<'a> {
    signed: &'a str,
    mac: Vec<u8>,
    until: u64,
    /// Who asked for it, if that wasn't the job itself with GitHub's proof.
    issuer: Option<&'a str>,
    repository: &'a str,
}

impl Job<'_> {
    pub(crate) fn read(token: &str) -> Option<Job<'_>> {
        let (signed, mac) = token.strip_prefix(PREFIX)?.rsplit_once('_')?;
        let (until, whose) = signed.split_once('_')?;
        let (issuer, repository) = whose.split_once(OF).map_or((None, whose), |(issuer, of)| (Some(issuer), of));
        let mac = is_sha256(mac).then(|| from_hex(mac))?;
        let is_read = is_name(repository) && issuer.is_none_or(is_name);
        is_read.then_some(Job { signed, mac, until: until.parse().ok()?, issuer, repository })
    }

    /// Whether it is for this path. A job whose token an issuer asked for fetches crates, and nothing else.
    pub(crate) fn may(&self, path: &str) -> bool {
        self.issuer.is_none() || path.starts_with("/cargo/")
    }

    /// Whether it can be a good one now. Only then its key is asked for, so there are at most 2 of them.
    fn is_now(&self, now: u64) -> bool {
        (now + 1..=now + LIFE + SKEW).contains(&self.until)
    }

    /// Whether the Worker gave it out, and it is still good.
    pub(crate) async fn is_ours(&self, env: &Env) -> Result<bool, Fail> {
        if !self.is_now(seconds()) {
            return Ok(false);
        }
        let key = ours(date::of(self.until), env).await?;
        Ok(verify("HMAC", &key, &bytes(&self.mac), &bytes(self.signed.as_bytes())).await?.is_truthy())
    }

    /// Whose it is, if it is `ours`, or what to tell who sent it. A repository that is taken off the list is refused, and so
    /// is what an issuer asked for that is taken off it.
    pub(crate) fn who(&self, is_ours: bool, tokens: &Tokens) -> Result<String, String> {
        let has_issuer = self.issuer.is_none_or(|issuer| tokens.has_issuer(issuer, crate::today()));
        if is_ours && has_issuer && tokens.has_repository(self.repository, None) {
            Ok(self.issuer.map_or_else(|| self.repository.to_owned(), |issuer| format!("{issuer}/{}", self.repository)))
        } else if self.until <= seconds() && self.issuer.is_some() {
            Err("this job's token has ended\n".to_owned())
        } else if self.until <= seconds() {
            Err(format!("a job's token is good for {} hours, and this one's are over\n", LIFE / 3600))
        } else {
            Err("a token is needed\n".to_owned())
        }
    }
}

fn from_hex(text: &str) -> Vec<u8> {
    let digit = |b: u8| char::from(b).to_digit(16).and_then(|digit| u8::try_from(digit).ok()).unwrap_or_default();
    text.as_bytes().chunks(2).map(|two| two.iter().fold(0, |byte, b| (byte << 4) | digit(*b))).collect()
}

#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a time after 1970, and far below 2^53")]
fn seconds() -> u64 {
    (now() / 1000.0) as u64
}

fn bytes(bytes: &[u8]) -> Uint8Array {
    Uint8Array::from(bytes)
}

/// The key of GitHub's with this name, if there is one. An error if that can't be said now.
async fn githubs(issuer: &str, name: &str) -> Result<Option<CryptoKey>, Fail> {
    let named = |keys: &[(String, CryptoKey)]| keys.iter().find(|(known, _)| known == name).map(|(_, key)| key.clone());
    let (age, known) = GITHUBS.with_borrow(|(at, keys)| (now() - at, named(keys)));
    if age < FRESH && known.is_some() {
        return Ok(known);
    }
    // Anybody can send a proof with a name that isn't in the list, and make this ask. It may also be a new key of GitHub's.
    if age < SOONEST || now() - FAILED.get() < AFTER_FAILURE {
        return Err(Fail::Internal("GitHub was asked for its keys a moment ago, and the one of a proof wasn't there".to_owned()));
    }
    let (at, url) = (now(), format!("{issuer}/.well-known/jwks"));
    let got = upstream::get(&url, &Known::default(), WAIT, async |got| body(&url, &got.file(&url)?, MAX_KEYS).await).await;
    let keys = match got {
        Ok(list) => read_keys(&url, &list).await,
        Err(fail) => Err(fail),
    };
    let keys = keys.inspect_err(|_| FAILED.set(now()))?;
    let key = named(&keys);
    GITHUBS.set((at, keys));
    Ok(key)
}

/// The keys in GitHub's list that a proof may be signed with.
async fn read_keys(url: &str, list: &[u8]) -> Result<Vec<(String, CryptoKey)>, Fail> {
    #[derive(Deserialize)]
    struct List {
        keys: Vec<Key>,
    }
    #[derive(Deserialize)]
    struct Key {
        kid: String,
        kty: String,
        #[serde(default)]
        n: String,
        #[serde(default)]
        e: String,
    }
    let list: List = serde_json::from_slice(list).map_err(|error| Fail::Upstream(format!("{url}: {error}")))?;
    let how = object(&[("name", "RSASSA-PKCS1-v1_5".into()), ("hash", "SHA-256".into())]);
    let mut keys = Vec::new();
    for Key { kid, kty, n, e } in list.keys.into_iter().filter(|key| key.kty == "RSA") {
        let key = object(&[("kty", kty.into()), ("n", n.into()), ("e", e.into())]);
        let key = import_key("jwk", &key, &how, false, &Array::of1(&"verify".into())).await;
        // One that can't be read signs nothing here. The others do.
        match key {
            Ok(key) => keys.push((kid, key.unchecked_into())),
            Err(error) => console::error_1(&error),
        }
    }
    if keys.is_empty() {
        return Err(Fail::Upstream(format!("{url}: no key that a proof may be signed with")));
    }
    Ok(keys)
}

/// The Worker's own key for tokens that end on this day. There is a new one for each day, so none is of use for long.
async fn ours(day: u64, env: &Env) -> Result<CryptoKey, Fail> {
    if let Some(key) = OURS.with_borrow(|keys| keys.iter().find(|(of, _)| *of == day).map(|(_, key)| key.clone())) {
        return Ok(key);
    }
    let asked = within(WAIT, async {
        let response = env.ask_one(KEYS, &format!("?{day}")).await?;
        let key = JsFuture::from(response.text()?).await?.as_string().unwrap_or_default();
        Ok::<_, JsValue>((response.status(), key))
    });
    let late = || Fail::Internal(format!("no key for the tokens of jobs in {} s", WAIT / 1000));
    let (status, key) = asked.await?.ok_or_else(late)??;
    if status != 200 || !is_sha256(&key) {
        return Err(Fail::Internal(format!("no key for the tokens of jobs: {status}")));
    }
    let how = object(&[("name", "HMAC".into()), ("hash", "SHA-256".into())]);
    let uses = Array::of2(&"sign".into(), &"verify".into());
    let key: CryptoKey = import_key("raw", &bytes(&from_hex(&key)), &how, false, &uses).await?.unchecked_into();
    let today = crate::today();
    OURS.with_borrow_mut(|keys| {
        keys.retain(|(of, _)| *of >= today && *of != day);
        keys.push((day, key.clone()));
    });
    Ok(key)
}

/// A key for the Durable Object to keep, in hex.
pub(crate) fn new_key() -> String {
    let key = Uint8Array::new_with_length(32);
    random(&key);
    hex(&key.to_vec())
}

#[cfg(test)]
mod tests {
    use muztazh_tokens::sha256;

    use super::*;

    const HERE: &str = "https://a.example.com";

    /// As `base64_url` reads it.
    fn write(text: &str) -> String {
        const DIGITS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let digits = |three: &[u8]| {
            let bits = (0..3).fold(0, |bits, at| (bits << 8) | u32::from(three.get(at).copied().unwrap_or(0)));
            (0..=three.len()).map(|at| char::from(DIGITS[(bits >> (18 - 6 * at)) as usize & 63])).collect::<String>()
        };
        text.as_bytes().chunks(3).map(digits).collect()
    }

    fn claims(change: (&str, serde_json::Value)) -> String {
        let mut claims = serde_json::json!({
            "iss": ISSUER, "aud": HERE, "exp": 1_300, "nbf": 900, "repository": "tea/pot", "repository_owner_id": "7", "sub": "x",
        });
        claims[change.0] = change.1;
        claims.to_string()
    }

    fn read(head: &str, claims: &str) -> Result<String, &'static str> {
        let proof = format!("{}.{}.{}", write(head), write(claims), write("???>>>"));
        Proof::read(&proof, ISSUER, HERE, 1_000).map(|proof| {
            assert_eq!(proof.signature, b"???>>>");
            format!("{} {} {}", proof.repository, proof.owner, proof.key)
        })
    }

    #[test]
    fn a_proof_is_one_for_here_and_now() {
        let head = r#"{"alg":"RS256","kid":"k"}"#;
        assert_eq!(read(head, &claims(("sub", "y".into()))), Ok("tea/pot 7 k".to_owned()));
        // GitHub's clock is a little off.
        for (name, value) in [("exp", 941), ("nbf", 1_060)] {
            assert!(read(head, &claims((name, value.into()))).is_ok(), "{name}");
        }
        for (name, value) in [
            ("iss", "https://example.com".into()),
            ("aud", "https://b.example.com".into()),
            ("aud", serde_json::json!([HERE])),
            ("exp", 940.into()),
            ("exp", "1300".into()),
            ("nbf", 1_061.into()),
            ("repository", "tea pot".into()),
            ("repository_owner_id", "x".into()),
            ("repository_owner_id", serde_json::Value::Null),
        ] {
            assert!(read(head, &claims((name, value.clone()))).is_err(), "{name} {value}");
        }
        for head in [r#"{"alg":"none","kid":"k"}"#, r#"{"alg":"HS256","kid":"k"}"#, r#"{"alg":"RS256"}"#, "", "{"] {
            assert!(read(head, &claims(("sub", "y".into()))).is_err(), "{head}");
        }
        for text in ["", ".", "..", "a.b", "a.b.c", "é.é.é"] {
            assert!(Proof::read(text, ISSUER, HERE, 1_000).is_err(), "{text}");
        }
    }

    #[test]
    fn what_an_issuer_may_ask_for() {
        let read = |text: &str| Wanted::read(text).map(|wanted| (wanted.repository, wanted.seconds)).ok();
        assert_eq!(read(r#"{"repository":"tea/pot"}"#), Some(("tea/pot".to_owned(), 900)));
        for (seconds, is_good) in [(59, false), (60, true), (3600, true), (3601, false)] {
            let text = format!(r#"{{"repository":"tea/pot","seconds":{seconds}}}"#);
            assert_eq!(read(&text).is_some(), is_good, "{seconds}");
        }
        for name in ["", "tea", "/pot", "tea/", "tea/pot/x", "tea//pot", "tea/*", "tea/a b", "a+tea/pot", "tea/pot_1\\n"] {
            assert_eq!(read(&format!(r#"{{"repository":"{name}"}}"#)), None, "{name}");
        }
        // As long as a token can name one.
        for (length, is_good) in [(96, true), (97, false)] {
            let text = format!(r#"{{"repository":"tea/{}"}}"#, "x".repeat(length));
            assert_eq!(read(&text).is_some(), is_good, "{length}");
        }
        for text in ["", "{}", "[]", r#"{"repository":"tea/pot","seconds":-1}"#, r#"{"repository":"tea/pot","owner":1}"#] {
            assert_eq!(read(text), None, "{text}");
        }
    }

    #[test]
    fn a_jobs_token_says_whose_it_is_and_until_when() {
        let mac = sha256("x");
        let token = format!("mzj_90000_tea_x/pot_{mac}");
        let job = Job::read(&token).unwrap();
        assert_eq!((job.signed, job.until, job.repository, hex(&job.mac)), ("90000_tea_x/pot", 90_000, "tea_x/pot", mac.clone()));
        let good = [90_000 - LIFE - SKEW, 89_999].map(|now| job.is_now(now));
        let bad = [90_000 - LIFE - SKEW - 1, 90_000].map(|now| job.is_now(now));
        assert_eq!((good, bad), ([true; 2], [false; 2]));
        let token = format!("mzj_90000_my_mek+tea_x/pot_{mac}");
        let job = Job::read(&token).unwrap();
        assert_eq!((job.signed, job.until), ("90000_my_mek+tea_x/pot", 90_000));
        assert_eq!((job.issuer, job.repository), (Some("my_mek"), "tea_x/pot"));
        assert_eq!(["/cargo/index/config.json", "/cargo", "/maven/central/x", "/"].map(|path| job.may(path)), [true, false, false, false]);
        for bad in [format!("mzj_1_+a/b_{mac}"), format!("mzj_1_a+_{mac}"), format!("mzj_1_a+b+c_{mac}")] {
            assert_eq!(Job::read(&bad), None, "{bad}");
        }
        for bad in ["mzj_", "mzj_1_a", &token[1..], &token[..token.len() - 1], &format!("mzj_x_a_{mac}"), &format!("mzj_1_a b_{mac}")] {
            assert_eq!(Job::read(bad), None, "{bad}");
        }
    }
}
