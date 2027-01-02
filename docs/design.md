# Design

Status: **a Cloudflare Worker and nothing else, decided on 2026-12-29.** It serves crates, Maven's repositories and plain
downloads. It was deployed on 2026-12-29, and CI jobs of several repositories fetch through it. Of what follows, `muztazh setup` for all but cargo and Gradle isn't built.

## The design

One Rust program that runs as a Cloudflare Worker, with its files in Cloudflare R2. There is no server, no disk and no
AWS service. Every request needs a token. Formats come one at a time: crates, Maven, plain downloads for Bazel, Python,
npm, Go.

It serves CI, builders and developers' machines, for every repository under active development. If it is down, builds
use the public registries.

## Who needs what

Read from both repositories on 2026-12-28.

| | How it fetches today | What it needs from here |
| --- | --- | --- |
| mek's jobs | A fetch phase with the network on, then the command runs offline. What it fetched is packed and kept in a bucket for each repository, so a changed lockfile downloads everything again | crates, Maven and Bazel's downloads. No secret may be on the job's machine |
| mek's boxes | `--net registries` allows 13 package hosts through mek's own proxy | One host in place of 13, later |
| GitHub Actions | Each run downloads from the public registries, or restores a cache kept for its repository | One cache for all repositories |
| Developers' machines | From the public registries | The same, with a token for each machine |
| grotz | Nothing: its actions have no network. Whoever builds on it (a laptop, CI, mek) fetches first, with Bazel | Bazel's downloads: crates, Maven files, archives, toolchains |

Crates come first because both need them most. The three projects grotz's README measures (rust-build, mek, waaagh)
are all Rust. simee's build files and lockfiles name 1,180 packages by the crates.io index and 256 files on PyPI;
mek's docs count 474 Maven artifacts for simee's Android build.

mek's cache plan (`docs/caches.md` there) already has a store for *tool binaries*, checked by mek. This service is
for *packages* and doesn't replace it.

## How it works

```
client ──> answer ──> Cloudflare's cache ──> packages ──> R2
          (token)                               │
                                                └──> One, for what isn't in R2 ──> crates.io, Maven Central, ...
```

`answer` and `packages` are two entry points of one Worker, and `One` is a Durable Object.

- **`answer` checks the token**, and reads the path. What names nothing ends here. It asks the cache without the token,
  and with one spelling of the path, so that a file is one entry in it.
- **`packages` answers from R2.** What it answers is what Cloudflare's cache keeps: a file for ever, an index or a
  "no such file" for as long as it is good, an error never.
- **One fetch for many.** Of the Durable Object with a file's name there is one in the world, so all who miss the same
  file at the same time wait for one download. It goes on if the client that started it leaves. The object sends the
  file into R2, and every client gets it from there.
- **Files that never change** (a crate, a jar, a wheel) are sent with `immutable`. R2 has a crate under its SHA-256,
  and a Maven file under its path, with its checksum beside it.
- **Nothing that fails its check is kept, or sent to its end.** A package without a checksum is refused; many plain
  downloads have none (below). R2 is told the checksum before the file. It compares while the
  file arrives, and an object has its name only when all of it is there and fits. Otherwise the answer is a 502.
- **Indexes** (which versions exist) are good for 5 minutes, then checked upstream with `If-None-Match`. The Durable
  Object knows when that was last done, and tells the cache how much of the 5 minutes is left. After that the
  cache has to ask again (`must-revalidate`): it would otherwise answer an error with what it had, for ever and
  unmarked.
- **A crate's index is good for an hour** if the `let-through` list has no line on the crate, nor on who published a
  version of it before: a version that comes out
  meanwhile would be held for days anyway. For 12 hours more, or as long as versions are held if that is less, Cloudflare's cache
  answers with the old one while it asks for the new one (`stale-while-revalidate`), so that no build waits for the check.
  Each of Cloudflare's places has a copy of its own. One that has none yet gets the old one from R2 for the same time, good for
  10 seconds there, while the Durable Object asks for the new one. After that, an error is an error
  (`stale-if-error=0`). An index with a held version in it, or from before its registry went down, isn't given out old.
  With a line it is 5 minutes, as our own versions are wanted at once, and so
  it is without the hold. While a version in it is held, the cache has the answer for 5 minutes only, so that a new line counts
  soon. A version that is yanked or deleted is seen to be so 13 hours later at most, and mostly within one. Before a file is
  fetched for the first time, an index older than 5 minutes is checked again.
- **What Bazel's registry says of one version of a module** is good for a day. A build without a cache of its own asks for
  hundreds of these small files, many of them only once another has come, so each wait counts. The
  registry's rules forbid changing them. Where one is changed all the same, a build can fail until the day is over: its
  lockfile has the new file's hash, or it gets one new file and one old, as each has its own day. A version that is taken
  out stays here as long.
- **A crate's address has its hash**: cargo puts the SHA-256 from its index into it. So the address is good for ever,
  and a version that is deleted and published again is another address. Bazel names only the version. For it the hash is
  looked up in the index here. Nobody waits for a check of that if it isn't an hour old: one older than 5 minutes is
  checked behind the answer, for who asks next. Only with a line on the `let-through` list it is checked before. The
  answer is good for 5 minutes, and for what is left of the index's hour after them Cloudflare's cache answers with the
  old file while it asks again. So a version that is deleted, not only yanked, is gone by its name within an hour of
  when its registry's index stops naming it. By its hash it isn't: who has that has a lockfile that names it, or an
  older copy of the index. While the registry doesn't answer, or not within 6 seconds, and for 30 seconds after, the
  index here does however old it is. Of a crate that is deleted as a whole it is deleted too, once somebody has asked
  and the registry has said so, and isn't back then. In that hour another file of the same version may have been
  published, but it would be held, so nobody wants it yet. So a crate with a line on the `let-through` list, or a
  version that is itself newer than the hold, isn't given out old. A publisher on the list isn't looked for here: if
  theirs is deleted and published again, the old file may be given out until the hour is over, and Bazel refuses it by
  its hash.
- **Two versions run side by side during a deploy**, and a Durable Object may keep the old code for 5 minutes after it. The
  new version's requests reach objects of the old one and the other way round, so what they say to each other, and what is
  kept in R2, must be understood by the version before too. What changes that takes two deploys.
- **Cloudflare's cache outlives a deploy.** By itself it would begin empty with each version of the Worker, and all
  clients would wait for R2 again. So what a version answers has to be right for the next one too. One that changes
  what an address answers raises `CACHE` in `worker/src/lib.rs`, which begins an empty cache for everybody. One that makes
  something else of the same file in R2 changes its `ETag` too, or clients that have the old one are told that it is
  current.
- **To take out a file that must not be served any more**, a crate that turns out to be malicious for one: see that its
  registry doesn't have it any more, or it is fetched again. Then delete it from R2 (`files/SHA-256` for a crate,
  `maven/REPOSITORY/PATH` for Maven's), raise `CACHE` and deploy. Ask for it afterwards: it must not come. Without a new
  number the cache may have it for a year, and nothing outside the Worker can empty it. A rollback to a version with an
  old number brings its answers back. A list of versions that are refused, which would do without the registry, isn't
  built.
- **What isn't there** is an answer too with Maven, where a build asks one repository after another for each package.
  The Durable Object notes it, and Cloudflare's cache keeps it as long as an index.
- **The plugin portal sends on** to where it keeps a plugin's files, with their SHA-256 in the address, and to Maven
  Central for the rest. The first is fetched from there. The second is the same file as Central's here. Any other
  address is refused.
- **Maven Central is asked by way of Google's copy of it.** Central itself answers what comes from a Worker with a 403
  (seen at the first deploy). Looked at on 2026-12-30: 670 addresses of 62 packages had the same answers, and the same
  SHA-1s, but for one list that was behind. A new version is mostly in the
  copy within 30 hours, 14 in the middle. But of 430 versions of one busy package since March 2025, 14 took over 2 days,
  and in April 2026 the copy stood still for 23 days: then no new version comes, also none that is let through at once.
  Few of the old files (147 of 1,339) have their SHA-1 in the copy's answer. The others have it in the file beside
  them, which is one request more.

### Large files

Clients give up after about 30 seconds without a byte, so a file of hundreds of MB has to be sent while it arrives. R2
shows a file only at its end. So a client waits 8 seconds for R2 to have the file. Then the Worker asks the registry for
it once more and passes that on, while the Durable Object goes on filling R2. It works the checksum out on the way and
holds back the last 64 KB until it is right. If it isn't, the connection ends early: the client has less than the
`Content-Length` it was told, which is an error to it. No cache keeps such an answer.

An answer that hasn't begun after 26 seconds is a 502, whatever it is waiting for.

The price is that each client that asks for a slow file in the time until R2 has it is a request to the registry. Pieces
that can be read while the rest arrives would avoid that, and need a store of their own beside R2's files, with its
own rules for what is right and what is left over. Not worth it for files that are fetched once.

A file has 2 minutes, and a second more for each 2.5 MB, up to 14 minutes: Cloudflare may end a Durable Object that
nobody has asked for 15.

### Checksums

| Format | What the file is checked against |
| --- | --- |
| Crates | `cksum` in the index |
| Maven | for a plugin's files, the SHA-256 in the address that the plugin portal sends on to. For the rest, the SHA-1 in the header of the answer, which Central has for every file and Google's copy of it for some, or else the first of `.sha1`, `.sha256` and `.sha512` beside the file. SHA-1 is the one that every file has (junit 4.13.2 has no `.sha256`). It finds a damaged file; against a forged one, a build needs hashes of its own, as in Gradle's `verification-metadata.xml` |
| npm | `dist.integrity` in the package's document |
| Python | the hash in the simple API |
| Go | the sum database. `go` checks it too, and its requests to the database go through here |
| Plain downloads | Gradle's `.sha256` file, or the MD5 that Google's storage (Bazel's hosts) names in the answer, and GitHub for some release files. An MD5 finds a damaged file. The other release files (8 of 13 looked at) and GitHub's archives have nothing: the first copy stays, and Bazel compares each file with the hash its build names. Cloudflare's cache has files without a checksum, and all of GitHub's, for an hour at a time: they may be wrong, or replaced there, and have to be deleted |

### When upstream is down

Files that are here keep being served. An index past its time is served as it was, for at most 7 days, marked
`x-cache: stale`. A file or index that isn't here is a 502, never a 404: a client must not conclude that a
package is gone. The one exception is a 404 that a Maven repository gave less than a day ago: builds ask one repository
after another, so without it one that is down would stop them all.

### Who may ask

- **Closed.** Every request needs a token, before the cache is asked. Without a list of tokens the Worker answers 503.
  An open proxy would pay for strangers' downloads.
- **A job of GitHub Actions gets a token of its own, and no repository keeps one.** GitHub signs a proof of which
  repository a job is of (OpenID Connect). `muztazh setup` sends it to `/token`. The Worker checks GitHub's signature,
  that the proof is for its own address and for now, and that the list names the repository and its owner's number. The
  token says whose it is and until when, 6 hours later, and has the Worker's signature (HMAC-SHA256), so nothing is kept
  of it. The key is a new one for each day. A Durable Object makes it and keeps it, not R2, and no path leads to it.
  A repository that is taken off the list is refused with the tokens it has. The owner's number is only checked when a
  token is given out: after a change of it, tokens of the owner before are good until they end.
- **A build service gives its own jobs their tokens.** Its machines have no proof that muztazh could check, but the service
  knows whose job each is. It is a client whose name begins with `issuer/`. Its own token gets no file, only tokens: it sends
  `/token` a repository that is on the list, and for how long (an hour at most). Such a token is for crates only, and can't
  ask for another. It has the issuer's name in it, signed, so taking the issuer or the repository off the list ends it
  within 10 seconds. The service's token stays on its server, and never reaches a machine. A version of the Worker from
  before this takes an issuer for a client like any other, and tells it that it has no proof (401) when it asks for a token.
- **Everything else that uses muztazh has a token with a last day**: every builder and every machine its own. A
  token has a name and a last day, is shown once, and is withdrawn alone (`muztazh token`). The log names the client of
  every request.
- **The list of tokens** is an object in R2, `tokens`: names, SHA-256s and last days, never a token, and the repositories
  whose jobs get one. No path that a
  client asks for leads to it. A Worker's instance uses the list it has for 5 seconds, and for 10 at most while it
  asks for a new one: that is how long a withdrawn token is good.
- If R2 doesn't give the list, an instance goes on with the one it has until that is an hour old, so that what is in the
  cache is still served. After that, or without a list, the answer is 503, never 401 or 404.
- Clients send tokens in three ways (cargo: the bare header; npm: `Bearer`; the rest: `Basic`). All three work.
- **Pull requests from forks get no token**, because GitHub gives them no proof, and no secrets. They use the public registries.

### What Cloudflare does

- It protects from floods of requests. One without a good token ends in `answer`: it reads the list at most, and only an
  instance that has no new one does.
- The route has to **fail closed**: where a Worker's limits are reached, Cloudflare can otherwise leave it out.
- The answers to clients are `private`, because a cache between here and them knows nothing of tokens. Cloudflare's
  own, behind the check, gets them as `public`.
- **Tested on Cloudflare on 2026-12-29**, because `workerd` has no cache: a second request is a hit, also of a file of
  137 MB; a client without a token gets a 401 for what is in the cache; 20 clients that ask for a new file at once get
  it from one fetch; a request for a part of a file gets all of it. Not tested yet: conditions, and the largest file
  that the cache keeps. Larger ones come from R2 each time.
- Cloudflare gives a Durable Object 30 seconds to end what it does when it updates its runtime or the Worker. A fetch
  that is cut off by that starts again with the next request.

### When muztazh is down

Bazel tries the public address after a rewritten one if it has a second line for it (README; tested by hand). cargo, Gradle, npm and uv ask only the address in their
configuration. So `muztazh setup` asks `/healthz` first, then whether the token is good, and sets a client up only then.
Otherwise it takes out what it had set up before, and the client uses the public registries. In CI that is at the start
of each job. On a machine that is kept, somebody has to run it in an outage. A token that is refused is an error,
because that doesn't get better by itself. A build that has started when muztazh goes down still fails. cargo builds all dependencies again after each change of
registry (tried on 2026-12-31 with 9 crates: 10 compiled after `setup`, and 10 after going back). Lockfiles hold checksums, so it doesn't
matter to a locked build which of the two a file came from.

### New versions are held for 3 days

A version is let through 3 days after it was published, because most malicious releases are found within days.
`HOLD_SECONDS` sets the time, and 0 turns it off. For crates:

- **In the index a held version is marked as yanked.** So cargo doesn't pick it, and picks an older one. Each line of
  crates.io's index says when its version was published (`pubtime`). A line without it isn't held.
- **Its file is refused**, with a 403 that names the version and when it is let through, which cargo prints. So a lock
  file that already names it fails, and not as if there were no such version: hidden from the index, it would. The file
  isn't fetched either. One that is in R2 was let through once, and stays.
- **A list lets versions through at once**: urgent fixes, and packages of our own. It is the object `let-through` in R2,
  with a line for each, `cargo NAME VERSION` or `maven GROUP:ARTIFACT VERSION`, or for a publisher (below). It is read again after a minute, and an
  index that has the version may be in the cache for 5. One from before the version, of a crate that had no line, may
  be there for an hour. Without the list nothing is let through early. While it can't be read, and never was
  before, every crate's index is good for 5 minutes only: nobody knows which it names.
- The index says when a file's version was published. Where it isn't in R2 yet, it is fetched before the file. A file
  that the index doesn't name isn't given out, even if its registry still has it: it may have been taken back.
- **A line for a publisher** (`cargo from github:OWNER`, `cargo from user:NUMBER`) stands for all that they publish. A crate's
  name says nothing about that, and neither does its index, so crates.io's API is asked. For a version from a workflow
  (trusted publishing) it has the repository, which GitHub signed for, and for the others the user whose token it was. What
  an author writes into `Cargo.toml` doesn't count.
  - Asked is only about versions that are held, and only if there is such a line: without one the API is never asked. 50
    versions of a crate are one question. Of over 100 that are held, the older ones stay held. The Durable Object of the crate's index keeps the answer, by the SHA-256 of the
    file: a version that is deleted and published again, maybe by somebody else, is another one.
  - crates.io allows one request a second. One Durable Object for all crates gives out the turns, 1.1 s apart. A file goes before
    the indexes, also when the question about its crate is in the line for an index already. One may be in the line for 2 minutes,
    which is enough for over 100 crates, and may go on waiting after that. An index that wouldn't get its turn in that time isn't
    let in, and nobody is when 1,000 wait, so that the object can still answer when thousands of crates are new. At first it was one line for all, a minute long, and files were turned away: cargo with 50
    new crates of ours, while 60 of others were in the line, failed after 11 seconds in one run and had them
    after 114 in another. Now it has them after 55, and 180 of ours after 207 (against a registry on the same Mac, 2027-01-01).
    A question goes on when its client has left: the next build needs the answer too.
  - **Without an answer a version is held.** The index doesn't wait for one: it is good for 10 seconds then, and the answer
    counts from the next on. It waited for up to 3 seconds at first, and a build that met 11 crates with something new took 12
    seconds for `cargo fetch` and not 4 (muztazh's own CI, one run each, 2027-01-01), for versions of others.
    The file waits for 15, and is a 502 then and no 403: it may be one of those let through. After a failure
    crates.io isn't asked about that crate for 30 seconds, or until its Durable Object is out of memory.
  - crates.io answers this to a Worker on Cloudflare too, in about 0.2 seconds (seen on 2027-01-01).
- **With Maven a group is enough** (`maven from GROUP`, for it and all below it), because Maven Central checks who owns
  the domain or account that a group is named after. The line counts for Google's repository and Gradle's plugin portal too;
  the portal checks less: mostly a plugin's first version, by hand. A group without a dot is refused, and so are those that
  Central shares out, like `io.github`. Shared domains, like `co.uk`, aren't known here.
- It guards updates made through muztazh, and isn't a wall: a build that uses the public registries isn't held.

Maven's lists of versions don't say when each was published, and the date of a file, its `Last-Modified`, isn't enough.
On Central it is the day of the upload, and many projects, Apache's among them, vote on an uploaded version for days
before they let it out (looked at on 2026-12-29: up to 9 days). In Google's copy of Central it is when the file was
copied, some hours after its list says that it changed. So:

- **A version is new if it wasn't in the copy of its list here**, when that was checked within the last 3 days. It was
  published when the list says that it changed.
- **A list that is seen for the first time**, or wasn't checked for 3 days, has only the dates of files, and those
  only if it has changed in the last 3 days. Asked for are those of the last version and the last release of each line
  of releases (`7.0`, `7.1`), and in the highest 5 lines of the last of each kind (`RC`, `Beta`), then of the ones
  before while they are new. If none of them says why the list changed, more of the same lines are asked for: 40 lines
  and 120 dates at most. If a list of Central's changed over 6 hours after the newest upload that was found, that
  version was let out then, and with it those uploaded up to 2 days earlier.
- **A list is given out without the versions that are held**, and its checksums are of that. Where it names one of
  them as the latest, it names the highest of the others.
- **A file is refused** if it was uploaded in the last 3 days, by the date in the answer that would bring it. For one of
  Central's from the last 30 days its list decides, or the list would offer a version for some hours whose files are
  refused. Its own date counts there only on its first day, for what the list missed, and where there is no list: 2 days of
  the 3 are left for the copying. Where that took longer, the list offers a version for up to a day before its files
  come. A version that isn't in its list yet is held.

What this misses:

- On a first look, a version that waited before it was let out, if a newer one has been uploaded since; and one from
  before a later version of its line and kind, if another says why the list changed. In the lists of 129 packages of
  Central's, replayed for each upload since 2024 (looked at on 2026-12-29), that was 4 of 7,748 uploads, but 94 of 568
  for Scala's library, whose list has its nightly builds. Such a version stays in the list, and its files are refused if
  they were uploaded in the last 3 days, or on Central in the last day. The replay was with Central's own dates,
  and wasn't repeated with those of Google's copy.
- A file that waited for over 30 days, one without a date, and new versions of a list beyond what R2 has room to note
  (4,000 bytes, about 120 versions).

What it holds too long:

- A version that was gone from its list and is there again, for 3 days, as if it were new.
- One that was uploaded up to 2 days before another that waited, and didn't wait itself, for up to 2 days.
- On a first look, an old version, if none of the dates that were asked for says why the list changed. That was 1 of
  those 8,316 uploads.

Gradle doesn't show the text of a refusal, only the address and
`403`; for a Maven repository muztazh itself answers 403 for nothing else.

To be built with the other formats: PyPI and Go's proxy have a time for each version. npm: below.

### npm, as it will be

Not built, and put off: it brings no speed (the end of this section). Its use is the hold of 3 days, and builds while
npm is down. Settled before the code (2027-01-02), and looked at with npm 11.21, bun 1.5 and ten packages' documents.

**What a client asks for.** With a lockfile, `npm ci` and `bun install --frozen-lockfile` ask only for files,
`/npm/NAME/-/FILE.tgz`. Without one they ask for a package's document first, `/npm/NAME`: bun in its short form
(`application/vnd.npm.install-v1+json`), npm in either. muztazh answers with the short form, which has no `time`. So
npm's own setting for a hold, `min-release-age`, does nothing through muztazh, and npm doesn't say so: a version
without a time passes. `muztazh setup npm` warns where it is set.

**Addresses.** `dist.tarball` keeps the address of registry.npmjs.org. So lockfiles don't change, and with a lockfile
both clients ask the configured registry. Without one npm does too, but bun fetches the files from npm itself. There
it has the hold, by the document, but not the rest. So with bun it is `bun install --lockfile-only` first and then
`--frozen-lockfile`. Were the address muztazh's, both would write it into their lockfiles.

**Held versions.**

- A version is held for 3 days from its entry in `time`, which npm writes and an author can't. Only the long document
  has it, which is up to 16 times as large as the short one (vite: 39 MB and 2.4). The short one has `modified`, which
  was never before the newest version's time. So the long one is asked for only if that is within the 3 days, and only
  `time` is kept of it while it arrives. A version without an entry there is held: nobody knows how new it is. If
  `modified` is older, all are let through.
- **A held version isn't in `versions`.** It is in `policyRestrictions.versions`, and the `message` there, one for all
  of them, names each with its day. npm prints that to who asks for the version, and bun says that there is none.
- **Its file is refused**, with a 403 whose body is `{"error": "muztazh-held: …"}`. npm prints that text. bun prints
  only the 403.
- **An optional dependency that is held is left out by npm without a word**, and programs for one system often come as
  such. If a lockfile names it, the build fails later, or not at all. If the lockfile is being written, it isn't in
  there, also not after the hold. bun warns, and goes on. `muztazh setup npm` has to say so, and the log has the
  refusal.
- The `let-through` list gets `npm NAME VERSION` and `npm from @SCOPE`. The second trusts all who may publish in the
  scope.

**Tags.** `latest` and the others never name a version that is held, or gone. Where one does, it names the highest
version below it that is let through: a release if it was one, or else of the same kind (`beta`), and one that isn't
deprecated if there is one. That may be one that the tag never named. Noting what it named before would be no better:
the note may be a year old. If there is none, the tag is left out. If that leaves no version at all, the document is a
403 like a file's.

**Deleted versions.** npm takes them out of `versions`, and a number is never given out twice. The times are those of
crates: a document is good for an hour, 5 minutes with a line on the `let-through` list, and may be given out old for
12 hours more while the new one is asked for, but not if it names a held version. So a deleted version is gone from
the document after 13 hours at most, and its file, which goes by its name, within the hour, as a crate's for Bazel. A
file is given out only while the document names it, and a package that npm doesn't know any more is deleted here too.
A lockfile that names a deleted version fails then, here as at npm.

**Checksums.** `dist.integrity` of the document is what a file is checked against, SHA-512 mostly, before R2 has it.
An old version without one has a SHA-1 in `dist.shasum` (1 of aws-sdk's 1,966). One without either is refused. A file
that doesn't fit is a 502, and nothing else is asked instead. The client compares the file with its lockfile besides:
muztazh never changes one, nor a hash in a document.

**Scopes and private packages.**

- muztazh asks npm without any token, so it can't get a private package, and can't give one to somebody else. It is a
  404 here. A client sends muztazh only muztazh's token: both keep tokens by address.
- A public package with a scope (`@types/node`) comes through like any other. Left to npm itself, much of a lockfile
  would be without the hold.
- **A scope with private packages on another host** keeps its own line, `@SCOPE:registry=…`, which goes before the
  general one. `muztazh setup npm` never changes or removes such a line, and doesn't make one. It says which scopes
  don't go through muztazh.
- **With npm, private packages on npm's own registry don't work beside muztazh.** npm asks the general registry for
  every file whose address is at registry.npmjs.org, whatever the scope's line says. So muztazh would learn the name,
  and the build would fail with a 404. bun asks the scope's. `muztazh setup npm` reads `~/.npmrc` and the project's
  `.npmrc`, and refuses where a scope's line or a token names registry.npmjs.org, and says why; also to who has the
  token only for publishing. What is set later, in CI for one, it can't see.
- A private name without a scope, or without its line, is asked for at npm, where a stranger may have registered it.
  That is so without muztazh too. The list of private names that are refused (below) has to be there before npm is.
- Nothing is published through muztazh. `npm audit`, which sends what a project uses, isn't passed on and fails. The
  one within `npm install` fails without a word. Whoever wants it asks npm itself.

**Limits.** A short document over 32 MB is refused, in words: a Durable Object has 128 MB in all. Of the ten,
renovate's has 39.

**What it is for.** Not speed: pgmem's 15 packages install in 0.5 to 0.7 seconds from npm itself with nothing cached,
and rust-build's lockfile of 585 in 2.2 to 2.4 with bun (five and three runs on a Mac, 2027-01-02). It is for the
hold, which npm needs more than the others, as its packages run code when they are installed; and for builds while npm
is down. It must not make those times worse: measured before and after, cold and warm, with pgmem first, then
rust-build.

### Private and public names

A private package name must never be looked up on a public registry, where a stranger could register it.

- Each registry has its own path (`/cargo/`, `/maven/central/`, `/npm/`). Nothing merges two into one list,
  so a public package can never win over a private one here.
- A list of private names and prefixes is refused before any request leaves. Not built.
- Hosting private packages is out of scope for now.
- The upstream addresses are fixed in the configuration. A client can't name a host, and redirects are errors unless
  the format lists the target. Plain downloads have a list of hosts in the code (`worker/src/download.rs`), and for each
  the hosts it may send on to: GitHub to where it has releases and archives, or to a repository's new name; Gradle to
  its own files, or to its releases on GitHub.

## How clients are set up

| Client | Setting |
| --- | --- |
| cargo | `muztazh setup cargo` writes `source.crates-io.replace-with` into `~/.cargo/config.toml`. Lockfiles don't change (tested) |
| Bazel | `muztazh setup bazel`: `--downloader_config` with `rewrite` lines, and `muztazh` as the `--credential_helper` for the token (README; tested by hand on 2026-12-31 with Bazel 7.0.0, 8.4.2 and 9.4.0: with every other host blocked, without a token, with a wrong one, and with the public addresses as second lines, also while nothing answered at the first) |
| Gradle | `muztazh setup gradle` writes an init script into `~/.gradle/init.d` that replaces the repositories' addresses (tested) |
| uv | `UV_DEFAULT_INDEX`, and `~/.netrc`. Its lockfile records the index's address: to be tested before promising no change |
| npm | `registry=` in `~/.npmrc` |
| Go | `GOPROXY`, and `~/.netrc` |

Only cargo's, Bazel's and Gradle's rows have been tried.

`config.json` tells cargo the address for the files: the one that the index was asked at.

## Choices

### Why only a Worker

The other choices were a Fly machine or a Cloudflare Container, with a disk, behind the Worker. The Worker was needed
in any case, to check the token before the cache. Alone it leaves nothing to keep running, to patch or to size, no
address to go around it by, and no second copy of a file to keep right. What a server would add is a fetch that lives
longer than 30 seconds past an update, and files on a disk next to it; a Worker has its files in R2 at the same place,
and R2's checksums do what the server's own code did.

What it gives up: mek's and grotz's machines reach it through the internet and not a private network, and a registry
that limits requests by address sees Cloudflare's, which others use too. To be watched when it is deployed.

### Where files live

In R2. Its transfer out is free.

### Cost

The alarm is Cloudflare's budget alert, by email, once a month's use of the whole account has cost a given amount. It is
set by hand, and there is no limit that turns clients away. It comes a day late, so a sudden flood is seen first in the
metrics.

### Metrics

Cloudflare's Analytics Engine has a line for each request of a client (README, "Metrics"): it keeps them for 3 months,
where the log has 7 days, and the log is what names each path. A line is written after the check of the token, so that a
flood without one costs no lines. Nothing is written about a file that is passed on and then cut off: the client sees
that, and the log.

### Language

Rust. The template, the checks and mek are Rust, and mek could link a format's code. grotz's proxy is Go, but nothing
in it would be shared.

## How it is tested

- Each format has a test that runs the **real client** with an empty home against muztazh, and muztazh against a
  registry on the same machine that counts requests. It runs in CI without the internet.
- The proof of caching: the second client builds while the registry is down, and the count hasn't moved.
- The same tests cover a wrong hash, a file cut off halfway, 40 requests at once, an upstream that is down, and a
  missing token.
- The Worker runs in Cloudflare's runtime (`workerd`) with a small R2 of the tests' own, that can be told to fail, to
  hang and to lose a file. Before a release, once with Cloudflare's own simulator of R2 (`wrangler dev`).
- By hand, before a release: a real project's lockfile against the real registry. On 2026-12-28, mek's `Cargo.lock`
  (399 crates) with `cargo fetch --locked`, on the prototype's server: the first run was 782 misses, the second,
  from an empty cargo home, 782 hits. On 2026-12-29, this repository's own `Cargo.lock` (126 crates) on the Worker
  with Cloudflare's simulator of R2: all of them came, and again from an empty cargo home without a request to
  crates.io. The same day, a Gradle 9.9.4 build with a plugin from the portal and libraries from Central and Google:
  112 misses, and none from a second, empty Gradle home. Four jars of 55 MB, with the wait cut to 1 second, were
  passed on whole, and were in R2 about when the client had them. The same day, the hold: a project with 35
  dependencies that are released often had 633 packages resolved directly, and 631 through muztazh, with older
  versions of those just released. The direct lock file was refused at the first new one. A Gradle build that asked
  for `latest.release` of a library published the day before got the version before it.

## Order

1. Crates. Done.
2. Maven: Central, Google and the Gradle plugin portal, with slow files sent while they arrive. Done.
3. What the first deploy needs: the hold on new versions, `muztazh setup` for cargo and Gradle, metrics (all done), and
   the cost alarm (a setting of the account).
4. Plain downloads from a list of hosts, for Bazel's archives and toolchains. Done.
5. Python, Go.
6. npm, put off: it brings no speed.
