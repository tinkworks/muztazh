//! One Durable Object for each file that is fetched, and for each index or list of versions. Cloudflare runs one instance
//! of it in the world, so that all who ask at the same time wait for one fetch. It puts the file into R2 and says so; the
//! file itself never goes through here to a client.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::future::pending;
use std::rc::Rc;

use futures_util::future::{FutureExt as _, LocalBoxFuture, Shared, join_all};
use js_sys::{Object, Promise, Reflect, Uint8Array};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::{JsFuture, future_to_promise};
use web_sys::{Request, Response, Url, console};

use crate::answer::{IS, SECONDS, X_CACHE, nothing, text};
use crate::asked::{Asked, Is};
use crate::cargo::{self, index_path};
use crate::cloudflare::{Bucket, Env, Kept, State, now, object, within};
use crate::fail::{Fail, said};
use crate::file::{Begun, MAX_SUM, Opened, in_header, md5, open, uploaded_at};
use crate::hold::{self, Good, Hold, INDEX, seconds};
use crate::job;
use crate::maven::{self, Kind, Sum};
use crate::publisher::{self, BY, MOST, Publishers};
use crate::turn::{FIRST, HURRY, LATER, LONGEST, Line, TURN, Turn};
use crate::upstream::{self, Got, Known, body, length, read};
use crate::versions::{self, Search};

/// The largest index file or list of versions taken. crates.io's largest, `swc_core`'s, had 17 MB in December 2026. An
/// instance has 128 MB, and an index is in it twice for each request that has it marked at the same time.
pub(crate) const MAX_INDEX: u32 = 32 << 20;
/// The largest file taken whose length its registry doesn't say: R2 has to know it before.
const MAX_UNSAID: u32 = 32 << 20;
/// Milliseconds all of an index may take, each time it is tried.
const WAIT_INDEX: u32 = 30_000;
/// And whatever else may hang: after this long a fetch has ended, so that the next request starts a new one.
const WAIT_FLIGHT: u32 = 900_000;
/// Milliseconds R2 has to say what is there. Without its answer the file is fetched.
const WAIT_R2: u32 = 3_000;
/// And to delete an index. Who asked is waiting, and R2 was asked once before: together that is less than `WAIT_WITH_COPY`.
const WAIT_FORGET: u32 = 1_000;
/// Milliseconds a fetch is waited for when there is a copy to answer with. The fetch goes on, for who asks next.
const WAIT_WITH_COPY: u32 = 5_000;
/// Milliseconds without asking an upstream that just failed about what is already here.
const REST: f64 = 30_000.0;
/// Milliseconds that an old index is good for while the new one is asked for.
const WHILE_OLD: f64 = 10_000.0;
/// How many seconds old "no such file" and "sent on" may get while upstream is down: the file may have been published
/// since.
const DAY: f64 = 24.0 * 3600.0;
/// Under this name R2 has beside an index when its newest version was published, and beside a list of Maven's the versions
/// that were new then.
pub(crate) const NEWEST: &str = "newest";
/// Under this name an object keeps its note.
const NOTE: &str = "note";
/// And under this one the object of a crate's index who published its versions.
const PUBLISHERS: &str = "publishers";
/// Milliseconds and bytes the answer of crates.io's API may have. A version has some KB there.
const WAIT_WHO: u32 = 10_000;
const MAX_WHO: u32 = 8 << 20;
/// Milliseconds for that and the wait before it, whatever hangs.
#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "far below 2^32")]
const WAIT_ASKING: u32 = (LONGEST as u32 + 30) * 1000;

/// How it was found out where something is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    /// It was known.
    Hit,
    /// Upstream sent it for this request, or for another at the same time.
    Miss,
    /// It was in R2, and upstream says it is current.
    Checked,
    /// It was known, and upstream doesn't answer.
    Stale,
    /// It was known, and is due. Upstream is asked meanwhile.
    Old,
}

impl Source {
    fn name(self) -> &'static str {
        match self {
            Source::Hit => "hit",
            Source::Miss => "miss",
            Source::Checked => "checked",
            Source::Stale => "stale",
            Source::Old => "old",
        }
    }
}

/// What upstream last said, and when.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Note {
    is: Is,
    checked: f64,
}

impl Note {
    fn read(text: &str) -> Option<Note> {
        let (checked, is) = text.split_once(' ')?;
        Some(Note { is: Is::read(is)?, checked: checked.parse().ok()? })
    }

    fn write(self) -> String {
        format!("{:.0} {}", self.checked, self.is.name())
    }
}

/// When what changes is checked again.
#[derive(Clone, Copy, PartialEq, Eq)]
enum When {
    Due,
    /// The same, but nobody waits for a crate's index that was here not too long ago.
    Meanwhile,
    /// Sooner than others, if it is one that may be old for longer.
    Soon,
    Now,
}

impl When {
    fn read(query: &str) -> When {
        match query {
            "?meanwhile" => When::Meanwhile,
            "?soon" => When::Soon,
            "?now" => When::Now,
            _ => When::Due,
        }
    }
}

/// The question who published versions of a crate.
type Asking = Shared<LocalBoxFuture<'static, Result<(), Fail>>>;

/// A fetch that is under way.
#[derive(Clone)]
struct Flight {
    done: Shared<LocalBoxFuture<'static, Result<(Is, Source), Fail>>>,
    /// Whether a registry has begun to send the file: then it isn't missing any more, however long it takes.
    coming: Rc<Cell<bool>>,
}

#[wasm_bindgen]
pub struct One(Rc<Inner>);

struct Inner {
    state: State,
    env: Env,
    running: RefCell<Option<Flight>>,
    /// Until when upstream isn't asked about what is already known.
    rest: Cell<f64>,
    /// The question who published versions of this crate, while it is under way, and until when it isn't asked again.
    asking: RefCell<Option<Asking>>,
    rest_who: Cell<f64>,
    /// Who waits to ask crates.io's API, in the one object that has the line.
    line: RefCell<Line>,
}

#[wasm_bindgen]
impl One {
    #[wasm_bindgen(constructor)]
    pub fn new(state: JsValue, env: JsValue) -> One {
        let (state, env) = (state.unchecked_into(), env.unchecked_into());
        let (running, rest, asking, rest_who, line) = Default::default();
        One(Rc::new(Inner { state, env, running, rest, asking, rest_who, line }))
    }

    /// For a path that names something: sees to it that it is in R2, or says where else it is. With `?now` an index is
    /// checked although it isn't due, and with `?meanwhile` a crate's index that is due is checked, but nobody waits for it. With `?soon` it is checked if it is older than one that is good for the shortest time. With `?known` upstream isn't asked: it is a 404 if nothing was noted.
    /// With a `publisher::query` it is found out who published these versions of a crate. What is known of that is in each answer about its index.
    pub fn fetch(&self, request: Request) -> Promise {
        let inner = Rc::clone(&self.0);
        future_to_promise(async move {
            let url = Url::new(&request.url())?;
            if url.pathname() == job::KEYS {
                return Ok(inner.key(&url.search()).await?.into());
            }
            if url.pathname() == TURN {
                let turn = inner.turn(&url.search()).await;
                return Ok(turn.or_else(|fail| text(fail.status(), &format!("{fail}\n")))?.into());
            }
            let (asked, query) = (Asked::read(&url.pathname()), url.search());
            let index = if let Some(Asked::Cargo(cargo::Asked::Index(name))) = &asked { Some(name.clone()) } else { None };
            let got = match asked {
                Some(_) if query == "?known" => inner.known().await,
                Some(_) if let (Some(name), Some((wanted, is_first))) = (&index, publisher::wanted(&query)) => {
                    inner.find_out(name, &wanted, is_first).await.map(|()| (Is::Here, Source::Hit, 0.0))
                }
                Some(asked) => inner.see_to(asked, When::read(&query)).await,
                None => Err(Fail::Missing),
            };
            Ok(match got {
                Ok((is, source, good_for)) => {
                    let response = nothing(204)?;
                    response.headers().set(IS, is.name())?;
                    response.headers().set(X_CACHE, source.name())?;
                    response.headers().set(SECONDS, &format!("{:.0}", good_for / 1000.0))?;
                    if index.is_some() {
                        response.headers().set(BY, &inner.publishers().await?.write())?;
                    }
                    response
                }
                Err(fail) => text(fail.status(), &format!("{fail}\n"))?,
            }
            .into())
        })
    }
}

impl Inner {
    /// The key that tokens of jobs are signed with if they end on this day, a number after `?`. It is made when it is first
    /// asked for. Never in R2, which more people can read. Only this day's and the next one's are used, so two places do:
    /// a new key replaces the one of two days before.
    async fn key(&self, day: &str) -> Result<Response, JsValue> {
        let day = day.trim_start_matches('?');
        let today = crate::today();
        // Another day is one of a clock that is wrong, and its key would replace one that is in use.
        let Some(number) = day.parse::<u64>().ok().filter(|day| (today..=today + 1).contains(day)) else {
            return text(404, "not found\n");
        };
        let (place, storage) = (if number % 2 == 0 { "even" } else { "odd" }, self.state.storage());
        // While storage is asked, no other request of this object goes on, so that two can't make a key each.
        let kept = storage.get(place).await?.as_string().unwrap_or_default();
        if let Some((_, key)) = kept.split_once(' ').filter(|(of, _)| *of == day) {
            return text(200, key);
        }
        let key = job::new_key();
        storage.put(place, &format!("{day} {key}")).await?;
        text(200, &key)
    }

    /// Answers when crates.io's API may be asked about a crate.
    async fn turn(&self, query: &str) -> Result<Response, Fail> {
        if let Some(name) = query.strip_prefix(HURRY) {
            self.line.borrow_mut().hurry(name);
            return Ok(nothing(204)?);
        }
        let (name, is_first) = match (query.strip_prefix(FIRST), query.strip_prefix(LATER)) {
            (Some(name), _) => (name, true),
            (_, Some(name)) => (name, false),
            _ => return Ok(text(404, "not found\n")?),
        };
        let longest = self.env.seconds("TURN_SECONDS", LONGEST)?;
        loop {
            let turn = self.line.borrow_mut().ask(name, is_first, longest, now());
            match turn {
                Turn::Now => return Ok(nothing(204)?),
                Turn::TooLong => return Ok(text(503, "too many are waiting\n")?),
                #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a second at most")]
                Turn::Wait(more) => within(more as u32 + 1, pending::<()>()).await?,
            };
        }
    }

    async fn publishers(&self) -> Result<Publishers, JsValue> {
        Ok(Publishers::read(&self.state.storage().get(PUBLISHERS).await?.as_string().unwrap_or_default()))
    }

    /// Sees to it that it is known who published these versions of a crate, but for those that crates.io's API doesn't have yet.
    /// `is_first` if a file is waited for.
    async fn find_out(self: &Rc<Self>, name: &str, wanted: &[(String, String)], is_first: bool) -> Result<(), Fail> {
        // The first time it may be a question of somebody else's that is waited for.
        for round in 0..3 {
            let known = self.publishers().await?;
            let missing: Vec<_> = wanted.iter().filter(|(_, sha256)| known.of(sha256).is_none()).take(MOST).cloned().collect();
            if missing.is_empty() || now() < self.rest_who.get() {
                break;
            }
            let asking = self.asking.borrow().clone();
            if is_first && asking.is_some() {
                // If that fails the question comes as late as it would have, and who waits is told.
                let _ = self.env.ask_one(TURN, &format!("{HURRY}{name}")).await;
            }
            let is_others = asking.is_some();
            let got = asking.unwrap_or_else(|| self.ask_who(name.to_owned(), missing, is_first)).await;
            // An index is turned away where a file is still let in. If crates.io itself failed, it is left alone.
            if got.is_err() && is_first && is_others && round < 2 && now() >= self.rest_who.get() {
                continue;
            }
            got?;
        }
        Ok(())
    }

    /// Asks crates.io. It goes on when nobody waits for it any more.
    fn ask_who(self: &Rc<Self>, name: String, wanted: Vec<(String, String)>, is_first: bool) -> Asking {
        let inner = Rc::clone(self);
        let work = async move {
            let late = || Fail::Upstream(format!("crates.io: who published {name} didn't come in {} s", WAIT_ASKING / 1000));
            let had_turn = Cell::new(false);
            let ask = async {
                inner.take_turn(&name, is_first).await?;
                had_turn.set(true);
                inner.ask_crates_io(&name, &wanted).await
            };
            let got = within(WAIT_ASKING, ask).await.map_err(Fail::from).and_then(|got| got.ok_or_else(late)?);
            // One that it doesn't know may be a moment too new for it. Who only waited too long may go on waiting at once.
            if had_turn.get() && !matches!(got, Ok(true)) {
                inner.rest_who.set(now() + REST);
            }
            if let Err(fail) = &got {
                console::error_1(&fail.to_string().into());
            }
            inner.asking.take();
            got.map(|_| ())
        };
        let work = work.boxed_local().shared();
        let all = work.clone();
        self.state.wait_until(&future_to_promise(async move {
            // Whoever waits for it is told.
            let _ = all.await;
            Ok(JsValue::UNDEFINED)
        }));
        self.asking.replace(Some(work.clone()));
        work
    }

    /// Waits until crates.io may be asked about this crate.
    async fn take_turn(&self, name: &str, is_first: bool) -> Result<(), Fail> {
        let turn = format!("{}{name}", if is_first { FIRST } else { LATER });
        let said = self.env.ask_one(TURN, &turn).await?;
        match said.status() {
            204 => Ok(()),
            503 => Err(Fail::Upstream(format!("crates.io: who published {name}: too many questions are waiting"))),
            status => {
                let why = JsFuture::from(said.text()?).await?.as_string().unwrap_or_default();
                Err(Fail::Internal(format!("the turn of {name}: {status} {}", why.trim_end())))
            }
        }
    }

    /// Returns whether crates.io knew all of them.
    async fn ask_crates_io(&self, name: &str, wanted: &[(String, String)]) -> Result<bool, Fail> {
        let url = &publisher::address(&self.env.base("CARGO_API", "https://crates.io/api/v1")?, name, wanted);
        let got = upstream::once(url, &Known::default(), WAIT_WHO, async |got| body(url, &got.file(url)?, MAX_WHO).await).await;
        let text = got.map_err(|fail| match fail {
            // Its index has it.
            Fail::Missing => Fail::Upstream(format!("{}: no such crate", upstream::shown(url))),
            fail => fail,
        })?;
        let said = wrong(upstream::shown(url), publisher::read(&text))?;
        let knew_all = wanted.iter().all(|(_, sha256)| said.of(sha256).is_some());
        let mut all = self.publishers().await?;
        all.add(said);
        self.state.storage().put(PUBLISHERS, &all.write()).await?;
        Ok(knew_all)
    }

    /// The fetch that is under way, or a new one. It goes on when nobody waits for it any more.
    fn fly(self: &Rc<Self>, asked: Asked) -> Flight {
        let mut running = self.running.borrow_mut();
        if let Some(flight) = &*running {
            return flight.clone();
        }
        let (inner, coming) = (Rc::clone(self), Rc::new(Cell::new(false)));
        let work = Rc::clone(self).fetch_now(asked, Rc::clone(&coming));
        let done = async move {
            let late = || Fail::Internal(format!("a fetch didn't end in {} s", WAIT_FLIGHT / 1000));
            let got = within(WAIT_FLIGHT, work).await.map_err(Fail::from).and_then(|got| got.ok_or_else(late)?);
            if let Err(fail @ (Fail::Upstream(_) | Fail::Internal(_))) = &got {
                console::error_1(&fail.to_string().into());
            }
            inner.running.take();
            got
        };
        let done = done.boxed_local().shared();
        let all = done.clone();
        self.state.wait_until(&future_to_promise(async move {
            // Whoever waits for it is told.
            let _ = all.await;
            Ok(JsValue::UNDEFINED)
        }));
        let flight = Flight { done, coming };
        *running = Some(flight.clone());
        flight
    }

    /// Sees to it that something is in R2, if there is such a thing. Says where it is, and for how many milliseconds that
    /// is good.
    async fn see_to(self: &Rc<Self>, asked: Asked, when: When) -> Result<(Is, Source, f64), Fail> {
        let index = self.env.seconds("INDEX_SECONDS", INDEX)?;
        let ttl = match &asked {
            Asked::Cargo(cargo::Asked::Index(_)) => Good::read(&self.env)?.held,
            _ if asked.is_settled() => self.env.seconds("SETTLED_SECONDS", DAY)?,
            _ => index,
        };
        let due = match when {
            When::Due | When::Meanwhile => ttl,
            When::Soon => ttl.min(index),
            When::Now => 0.0,
        };
        let stale = self.env.seconds("STALE_SECONDS", 7.0 * DAY)?;
        let gone = self.env.seconds("MISSING_SECONDS", DAY)?;
        let note = self.note().await?;
        // Whether a file is here, only R2 says: nobody asks while it is.
        let note = note.filter(|note| !(asked.is_file() && note.is == Is::Here));
        let age = note.map_or(f64::INFINITY, |note| now() - note.checked);
        if let Some(note) = note {
            if age < due {
                return Ok((note.is, Source::Hit, ttl - age));
            }
            // A file never changes, nor does it where it was sent on to.
            if let (Is::In(repo), Asked::Maven(asked)) = (note.is, &asked)
                && asked.kind == Kind::File
                && there(&self.env.files(), &maven::Asked { repo, ..asked.clone() }.key()).await.is_some()
            {
                return Ok((note.is, Source::Hit, ttl));
            }
        }
        let copy = note.filter(|note| age < if note.is == Is::Here { stale } else { stale.min(gone) });
        // Not for long: upstream may be back soon.
        let old = copy.map(|note| (note.is, Source::Stale, REST.min(ttl)));
        let coming = self.running.borrow().as_ref().is_some_and(|flight| flight.coming.get());
        if let Some(old) = old.filter(|_| now() < self.rest.get() && !coming) {
            return Ok(old);
        }
        let path = asked.path();
        let is_index = matches!(asked, Asked::Cargo(cargo::Asked::Index(_)));
        let Flight { done, coming } = self.fly(asked);
        if when == When::Meanwhile && is_index && note.is_some_and(|note| note.is == Is::Here) && age < ttl + hold::meanwhile_of(&self.env)?
        {
            return Ok((Is::Here, Source::Old, WHILE_OLD.min(ttl)));
        }
        let good = |got: Result<(Is, Source), Fail>| got.map(|(is, source)| (is, source, ttl));
        let Some(old) = old else { return good(done.await) };
        match within(WAIT_WITH_COPY, done.clone()).await? {
            Some(Err(Fail::Upstream(_) | Fail::Internal(_))) if !coming.get() => Ok(old),
            Some(got) => good(got),
            // Who asked passes it on when that takes too long.
            None if coming.get() => good(done.await),
            None => {
                let why = format!("{path}: no answer in {} s, so what is known is used", WAIT_WITH_COPY / 1000);
                console::error_1(&why.into());
                self.rest.set(now() + REST);
                Ok(old)
            }
        }
    }

    async fn note(&self) -> Result<Option<Note>, Fail> {
        Ok(self.state.storage().get(NOTE).await?.as_string().as_deref().and_then(Note::read))
    }

    async fn known(&self) -> Result<(Is, Source, f64), Fail> {
        let note = self.note().await?.ok_or(Fail::Missing)?;
        Ok((note.is, Source::Hit, 0.0))
    }

    async fn fetch_now(self: Rc<Self>, asked: Asked, coming: Rc<Cell<bool>>) -> Result<(Is, Source), Fail> {
        let checked = now();
        let got = self.ask(&asked, &coming).await;
        self.rest.set(if matches!(got, Err(Fail::Upstream(_))) && !coming.get() { now() + REST } else { 0.0 });
        let (is, source) = got?;
        if !(asked.is_file() && is == Is::Here) {
            self.state.storage().put(NOTE, &Note { is, checked }.write()).await?;
        }
        Ok((is, source))
    }

    async fn ask(&self, asked: &Asked, coming: &Cell<bool>) -> Result<(Is, Source), Fail> {
        match asked {
            Asked::Cargo(cargo::Asked::Index(name)) => {
                let url = format!("{}/{}", self.env.base("CARGO_INDEX", "https://index.crates.io")?, index_path(name));
                // A crate that isn't there is no answer worth a note: cargo asks for those that others name.
                match self.index(&url, &index_key(name), MAX_INDEX, async |text| wrong(&url, cargo::check(text, name))).await {
                    Ok(Ok(source)) => Ok((Is::Here, source)),
                    Ok(Err(to)) => Err(upstream::sent_on(&url, &to)),
                    Err(Fail::Missing) => {
                        self.forget(&index_key(name)).await;
                        Err(Fail::Missing)
                    }
                    Err(fail) => Err(fail),
                }
            }
            Asked::Cargo(cargo::Asked::File { sha256, .. }) => self.file(asked, &file_key(sha256), coming).await,
            // A build asks one repository after another for each package, so that one has nothing is worth a note.
            Asked::Maven(maven) => match self.in_repository(asked, maven, coming).await {
                Err(Fail::Missing) => Ok((Is::Missing, Source::Miss)),
                got => got,
            },
            Asked::Cargo(cargo::Asked::Version { .. }) => Err(Fail::Missing),
            Asked::Download(download) if download.is_file() => self.file(asked, &download.key(), coming).await,
            // Bazel checks these itself, by its lockfile.
            Asked::Download(download) => {
                let url = &download.url(&self.env)?;
                match self.index(url, &download.key(), MAX_INDEX, async |_| Ok(Some(String::new()))).await? {
                    Ok(source) => Ok((Is::Here, source)),
                    Err(to) => Err(upstream::sent_on(url, &to)),
                }
            }
        }
    }

    /// Deletes an index that was here, as its crate was deleted. It would be back when its registry next doesn't answer.
    async fn forget(&self, key: &str) {
        let forget = async {
            let files = self.env.files();
            // The note is written after the index, and may have been lost. Most crates that aren't there never were.
            if self.note().await?.is_some() || files.head(key).await?.is_some() {
                files.delete(key).await?;
                // At the end: with it, this is tried again the next time.
                self.state.storage().delete(NOTE).await?;
            }
            Ok::<_, Fail>(())
        };
        let late = || Fail::Internal(format!("no answer in {} s", WAIT_FORGET / 1000));
        let done = within(WAIT_FORGET, forget).await.map_err(Fail::from).and_then(|got| got.ok_or_else(late)?);
        if let Err(fail) = done {
            console::error_1(&format!("{key} may still be in R2, though its crate isn't there: {fail}").into());
        }
    }

    async fn in_repository(&self, asked: &Asked, maven: &maven::Asked, coming: &Cell<bool>) -> Result<(Is, Source), Fail> {
        let key = &maven.key();
        let got = match maven.kind {
            Kind::File => return self.file(asked, key, coming).await,
            Kind::Metadata => {
                let url = &maven.url(&self.env)?;
                self.index(url, key, MAX_INDEX, async |text| self.new_ones(maven, wrong(url, maven::check(text))?).await).await?
            }
            Kind::Sum(sum) => {
                let url = &maven.url(&self.env)?;
                let check =
                    async |text: &[u8]| wrong(url, sum.read(text).map(|_| Some(String::new())).ok_or_else(|| "not a checksum".to_owned()));
                self.index(url, key, MAX_SUM, check).await?
            }
            // Worked out from the list here.
            Kind::MetadataSum(_) => return Err(Fail::Missing),
        };
        match got {
            Ok(source) => Ok((Is::Here, source)),
            Err(to) => Ok((Is::In(maven.sent_on(&self.env, &to)?), Source::Miss)),
        }
    }

    /// The versions in a list that are so new that they may be held, each with when it was published. The list doesn't have
    /// these times. But what wasn't in the copy here, checked a short time ago, is new, whatever the date of its files: they
    /// may have been uploaded long before. Only without such a copy the dates of the files have to do.
    async fn new_ones(&self, list: &maven::Asked, text: &str) -> Result<Option<String>, Fail> {
        let Some(hold) = Hold::now(&self.env).await? else { return Ok(None) };
        let (mut all, now) = (versions::versions(text), hold::time(now()));
        // No list has changed in the future, and it would be held until then.
        let changed = versions::updated(text).map(|at| at.min(now.clone()));
        // The highest first, for the case that there is no room for all.
        all.reverse();
        let old = self.copy(&list.key()).await;
        let old = old.as_ref().map(|(text, note)| (versions::versions(text), versions::noted(note).collect::<Vec<_>>()));
        let known = old.iter().flat_map(|(_, noted)| noted).filter(|(version, at)| hold.is_new(at) && all.contains(version));
        let known: Vec<(&str, &str)> = known.copied().collect();
        let checked = self.note().await?.filter(|note| note.is == Is::Here).map(|note| note.checked);
        if let Some((old, _)) = old.as_ref().filter(|_| checked.is_some_and(|at| hold.is_recent(at))) {
            let at = changed.filter(|at| hold.is_new(at)).unwrap_or(now);
            let old: HashSet<_> = old.iter().collect();
            let new = all.iter().filter(|version| !old.contains(version)).map(|version| (*version, at.as_str()));
            return Ok(Some(versions::note(new.chain(known))));
        }
        if changed.as_ref().is_some_and(|at| !hold.is_new(at)) {
            return Ok(Some(String::new()));
        }
        all.reverse();
        let mut search = Search::new(&all, changed.as_deref().and_then(seconds), hold.after());
        loop {
            let look = search.next();
            if look.is_empty() {
                break;
            }
            let dates = join_all(look.iter().map(async |at| match list.pom(all[*at]) {
                Some(pom) => uploaded_at(&self.env, &pom).await,
                None => Ok(None),
            }));
            for (at, date) in look.iter().zip(dates.await) {
                search.uploaded(*at, date?.as_deref().and_then(seconds));
            }
        }
        // Only there a file waits.
        let new = search.new_ones(list.repo == maven::Repo::Central);
        let new: Vec<_> = new.into_iter().map(|(version, at)| (version, hold::time(at * 1000.0))).collect();
        Ok(Some(versions::note(new.iter().map(|(version, at)| (*version, at.as_str())))))
    }

    /// The copy here of a list of versions, and what was noted with it.
    async fn copy(&self, key: &str) -> Option<(String, String)> {
        let kept = within(WAIT_R2, self.env.files().get(key)).await.ok()??.ok()??;
        let (content, note) = (kept.body()?, kept.note(NEWEST)?);
        let text = within(WAIT_R2, read(&content, kept.size(), MAX_INDEX)).await.ok()??.ok()??;
        Some((String::from_utf8(text).ok()?, note))
    }

    /// Fetches what changes, if it isn't the copy here. `check` returns what is noted as `NEWEST` beside it; without that
    /// note, as from a time when nothing was held, a copy is fetched again. Returns where upstream sends on to instead, if
    /// it does.
    async fn index(
        &self,
        url: &str,
        key: &str,
        max: u32,
        check: impl AsyncFn(&[u8]) -> Result<Option<String>, Fail>,
    ) -> Result<Result<Source, String>, Fail> {
        let (files, check) = (&self.env.files(), &check);
        let known = there(files, key)
            .await
            .filter(|kept| kept.note(NEWEST).is_some())
            .map_or_else(Known::default, |kept| Known { etag: kept.note("etag"), last_modified: kept.note("last-modified") });
        upstream::get(url, &known, WAIT_INDEX, |got| async move {
            let response = match got {
                Got::Same => return Ok(Ok(Source::Checked)),
                Got::Moved(to) => return Ok(Err(to)),
                Got::File(response) => response,
            };
            let bytes = body(url, &response, max).await?;
            let newest = check(&bytes).await?;
            let notes = Object::new();
            if let Some(newest) = newest {
                Reflect::set(&notes, &NEWEST.into(), &newest.into())?;
            }
            for header in ["etag", "last-modified"] {
                if let Some(value) = response.headers().get(header)? {
                    Reflect::set(&notes, &header.into(), &value.into())?;
                }
            }
            let how = object(&[("customMetadata", notes.into())]);
            // Only from the same answer: a checksum file may be of another version of the list.
            let sum = match in_header(&response)? {
                Some(sha1) => Some((Sum::Sha1, sha1)),
                None => md5(&response)?.map(|md5| (Sum::Md5, md5)),
            };
            if let Some((sum, hex)) = sum {
                Reflect::set(&how, &sum.name().into(), &hex.into())?;
            }
            files.put(key, &Uint8Array::from(&bytes[..]), &how).await.map_err(|error| not_kept(url, &error))?;
            Ok(Ok(Source::Miss))
        })
        .await
    }

    /// R2 compares the file with its checksum while it arrives, and keeps it only if it fits and is whole.
    async fn file(&self, asked: &Asked, key: &str, coming: &Cell<bool>) -> Result<(Is, Source), Fail> {
        let files = &self.env.files();
        // Another fetch may have ended between the look and this one's start.
        if there(files, key).await.is_some() {
            return Ok((Is::Here, Source::Hit));
        }
        let put = |Begun { url, response, sum }| async move {
            // R2 has to know the length before.
            let content = match (length(&response)?, response.body()) {
                (Some(_), Some(body)) => JsValue::from(body),
                _ => Uint8Array::from(&body(&url, &response, MAX_UNSAID).await?[..]).into(),
            };
            // Without one R2 still sees whether as much came as was said.
            let sum: Vec<_> = sum.iter().map(|(sum, hex)| (sum.name(), JsValue::from(hex))).collect();
            let how = object(&[&sum[..], &[("customMetadata", object(&sum).into())]].concat());
            files.put(key, &content, &how).await.map_err(|error| not_kept(&url, &error))
        };
        Ok(match open(&self.env, asked, || coming.set(true), put).await? {
            Opened::Here(_) => (Is::Here, Source::Miss),
            Opened::Moved(repo) => (Is::In(repo), Source::Miss),
        })
    }
}

/// What upstream sent isn't what was asked for.
fn wrong<T>(url: &str, got: Result<T, String>) -> Result<T, Fail> {
    got.map_err(|why| Fail::Upstream(format!("{url}: {why}")))
}

/// Not told apart: cut off, another file, or R2's own trouble.
fn not_kept(url: &str, error: &JsValue) -> Fail {
    Fail::Upstream(format!("{url}: not kept: {}", said(error)))
}

/// Where R2 has the index of a crate.
pub(crate) fn index_key(name: &str) -> String {
    format!("cargo/index/{}", index_path(name))
}

/// Where R2 has a file by its SHA-256.
pub(crate) fn file_key(sha256: &str) -> String {
    format!("files/{sha256}")
}

/// What R2 has, or `None` if it doesn't say in time.
async fn there(files: &Bucket, key: &str) -> Option<Kept> {
    let why = match within(WAIT_R2, files.head(key)).await {
        Ok(Some(Ok(kept))) => return kept,
        Ok(Some(Err(error))) | Err(error) => said(&error),
        Ok(None) => format!("no answer in {} s", WAIT_R2 / 1000),
    };
    console::error_1(&format!("R2, about {key}: {why}").into());
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_note_is_read_as_it_was_written() {
        for is in [Is::Here, Is::Missing, Is::In(maven::Repo::Central)] {
            let note = Note { is, checked: 1_798_502_400_123.0 };
            assert_eq!(Note::read(&note.write()), Some(note));
        }
        for bad in ["", "here", "x here", "1 there"] {
            assert_eq!(Note::read(bad), None, "{bad}");
        }
    }
}
