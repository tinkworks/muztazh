# muztazh

Fetches packages from public registries once, checks them, and serves them to every build.

A prototype: a Cloudflare Worker that serves Rust crates, Maven repositories and Bazel's downloads. Python, npm and Go
are planned ([docs/design.md](docs/design.md)).

## Install

The command `muztazh` makes tokens and sets up clients. Each [release](https://github.com/tinkworks/muztazh/releases) has
it for Linux (x86-64 and ARM, linked with musl) and for Macs with Apple's processors, as
`muztazh-<target>-v<version>.tar.gz` with a `.sha256` beside it. Or build it, with Rust 1.101 or later:

```bash
cargo install --locked muztazh
```

The Worker isn't in a release. It is deployed from a clone of [the repository](https://github.com/tinkworks/muztazh).

## On Cloudflare

### The first deployment

It takes a Cloudflare account, a domain whose DNS is at Cloudflare in that account, [wrangler](https://developers.cloudflare.com/workers/wrangler/) 4.107 or
later, the command `muztazh`, and Rust through rustup, which gets the version and the target that the repository names.

1. Sign in with `wrangler login`. On a new account, open Workers in the dashboard once, and R2 too: it wants a
   subscription, with a way to pay, before it makes a bucket.
2. Make the R2 bucket for the files, the indexes and the list of tokens: `wrangler r2 bucket create muztazh`.
3. Make a first token, and put the list of tokens into the bucket. `add` prints the token this once. Keep FILE, outside
   the clone: each later change starts from it, and a new one would withdraw every client that it doesn't name.

   ```bash
   muztazh token add example/laptop --tokens FILE --days 90
   wrangler r2 object put muztazh/tokens --remote --file FILE
   ```

4. In a clone of the repository, pack the Worker into `target/cloudflare/`, where `worker/wrangler.toml` looks:

   ```bash
   cargo run -p muztazh-worker-build
   ```

5. Turn "Always Use HTTPS" on for the domain, or a client with an `http://` address sends its token unencrypted. If the
   address was in use before, wait after the next step until the old answers of its DNS are over, or clients send their
   tokens to whoever was there: `dig ADDRESS` says now for how many seconds.
6. Deploy it, in `worker/`, to an address that is the Worker's alone:

   ```bash
   wrangler deploy --domain ADDRESS
   ```

   `curl https://ADDRESS/healthz` then prints `ok`. It can take some minutes until the name and its certificate are there.
7. Set a first client up, with the token from step 3. It says that cargo uses your address now, or what is wrong. From
   then on cargo needs `MUZTAZH_TOKEN` in every terminal:

   ```bash
   export MUZTAZH_URL=https://ADDRESS MUZTAZH_TOKEN=...
   muztazh setup cargo
   ```

What to know about the account and the address:

- `--domain` makes a "custom domain". A route would do too, but only one set to **fail closed**. Failing open,
  Cloudflare would leave the Worker out when one of its limits is reached.
- A budget alert (Manage Account, Billing, Billable Usage), if you want to hear of its cost: Cloudflare sends an email a
  day after an amount is reached, for all of the account together, and stops nothing.

### Deploying a new version

After the first deployment, in a clean checkout of `main`,

```bash
cargo run -p muztazh-worker-build -- deploy https://ADDRESS
```

packs the Worker and puts it in the old one's place step by step, with the `wrangler` that is signed in:

1. It uploads the new version and asks it a few things while clients still get the old one. With a client's token in
   `MUZTAZH_TOKEN`, a package's index is among them.
2. The new version gets 10% of the requests, until it answered 20 of clients and two minutes are over. Start a job that
   fetches through muztazh then, or it waits: after 20 minutes without enough it gives up.
3. It gets all requests, and is watched for two more minutes. Until then a second deploy is refused.

An error of the new version at any step gives all requests to the old one again, and the command fails and says why. An
error is an answer of 500 or more, one that the Worker logs, or a request that Cloudflare ended. So a registry that is down
just then ends a deploy too: run it again later. Each step ends only when a request that the command itself sent is seen in the
Worker's log, so that silence is never taken for success.

If something turns up later,

```bash
cargo run -p muztazh-worker-build -- back
```

gives all requests to the last other version that had them all, or to the one that is named after `back`. Right after a
version was put back it wants a name, as the one before is the bad one; after a `wrangler rollback` it can't know that, so
name one then too. It is also what ends a deploy that was broken off, by Ctrl-C for instance: until then both versions are in
use. What a bad version has put
into Cloudflare's cache or R2 stays there: [docs/design.md](docs/design.md) says how to take it out.

A version that adds, renames or removes a class of Durable Objects can't be deployed like this. That takes `wrangler deploy`,
which gives it all requests at once, and there is no way back from it.

### Tokens

Every request needs a token.

**Jobs of GitHub Actions** get one each, by themselves, so no repository keeps a secret. In the file of tokens, name the
repositories whose jobs may have one: a line for each, or `*` for all of an owner's.

```
github 263978716 tinkworks/*
```

The number is GitHub's for the owner, because a name can be somebody else's later: `gh api users/OWNER --jq .id`. The job
needs `id-token: write` and `MUZTAZH_URL`, and `muztazh setup` does the rest ("Setting a client up"). Its token is good
for 6 hours.

**A build service** that runs jobs on machines of its own asks for a token for each. Give it a token whose name begins with
`issuer/`, which gets no file, and keep that on its server:

```bash
muztazh token add issuer/example --bucket muztazh --days 90 --as MUZTAZH_SECRET -- fly secrets import --app example
```

Before a job's fetch the service sends this, for a repository that has a line in the file. `seconds` is 60 to 3600, and
900 if it is left out:

```bash
curl --fail-with-body https://muztazh.example.com/token --header @FILE-WITH-AUTHORIZATION \
  --json '{"repository":"owner/name","seconds":900}'
```

| Answer | |
|---|---|
| 200 | The token, in one line. It is for crates only, and for the fetch alone: don't leave it to the repository's own code. The header `x-issuer-until` has the last day of the service's own token: warn somebody in time |
| 400 | The body is wrong, and the text says how |
| 401 | The service's token isn't good, or not any more |
| 403 | The text begins with `muztazh-refused:`. The repository has no line |
| 5xx | muztazh can't now |

cargo takes it without a file, and Cargo.lock stays as it is:

```bash
cd AN-EMPTY-FOLDER
CARGO_REGISTRIES_MUZTAZH_TOKEN=… cargo fetch --locked --manifest-path REPOSITORY/Cargo.toml \
  --config 'source.crates-io.replace-with="muztazh"' \
  --config 'registries.muztazh.index="sparse+https://muztazh.example.com/cargo/index/"' \
  --config 'registries.muztazh.credential-provider="cargo:token"'
```

Later commands need the first two settings, and no token. The repository may be hostile, so for the fetch:

- **The folder is empty, and outside the repository.** In the repository cargo reads `.cargo/config.toml`, which can name a
  compiler or a proxy, and rustup `rust-toolchain.toml`: each could get at the token.
- **No earlier job could write to `CARGO_HOME`**, where cargo reads a `config.toml` too, nor to cargo itself.
- **None of the repository's code has run**, or still runs.
- **Take the token out of what cargo prints**, before anybody sees it or it is kept: everything from `mzj_` to the end of
  the line, as cargo cuts long lines, and a token without its last letters is soon guessed. A `Cargo.toml` that is a link to the
  process's environment makes cargo print it in its error. A git dependency can bring such a link, so looking for links in
  the repository isn't enough.

In cargo's error, `muztazh-held:` says that a version is too new, and until when. Don't fetch that one from elsewhere, or the
hold is for nothing. cargo's index can also leave such a version out, and then the error only says that there is none: a fetch from
elsewhere after any other error can get a version that muztazh holds.

To replace the service's token, add a second one (`issuer/example-2`), give it to the service, and remove the first
when the last token it asked for has ended: those end with it.

**Everything else** has one with a last day: every builder and every machine its own.

```bash
muztazh token add example/app-ci --tokens FILE --days 90
muztazh token list --tokens FILE
muztazh token remove example/app-ci --tokens FILE
```

`add` prints the token this once: the file has a line `name sha256 last-day` for each client. The Worker reads that
file as the object `tokens` in the bucket. `--bucket muztazh` in the place of `--tokens FILE` changes it there at once, with
wrangler, and keeps no file. **Only one person may change the list at a time**: most changes of somebody else's in the same
seconds are noticed, but one can undo the other without a word. `token list` shows what is there.

A program that stores secrets can take the token, so that it is on no screen. If the program fails, the token is
withdrawn. If you stop the command, it isn't: the command says first what to run then. A program that shows its input shows the token.

```bash
muztazh token add example/app-ci --bucket muztazh --as MUZTAZH_TOKEN -- fly secrets import --app example
```

A file that is changed by hand is put there so:

```bash
wrangler r2 object put muztazh/tokens --remote --file FILE
```

From then on a new token works, and a withdrawn one doesn't, after 10 seconds at most. If the object is gone, broken
or can't be read, the Worker goes on with the list it had until that is an hour old, and then answers 503. So deleting
it withdraws nobody at once: use `remove`, for each client.

A changed file keeps its owner and mode, but not an access list. A link to the file is refused.

### New versions wait 3 days

A version of a crate or of a Maven package is let through 3 days after it was published, and a file of a release on
GitHub 3 days after it was uploaded (Gradle's are releases of `gradle/gradle-distributions` there). Until then cargo and Gradle don't pick it, and a build that names it fails with a 403 that says until when. cargo shows that text. Gradle shows
only the address; ask for it with a token to see the text.

In crates' index such a version is marked as yanked, so `cargo update --precise` and `cargo install --version` say that
it was, though its author did no such thing.

To let versions through at once, put them on a list. Your own packages need one line for each publisher:

```
cargo from github:tinkworks
cargo from user:42
maven from org.slf4j
github tinkworks/* *
```

- `cargo from github:OWNER`, or `github:OWNER/REPOSITORY`: crates that a workflow there published with
  [trusted publishing](https://crates.io/docs/trusted-publishing). crates.io has noted that with the version. Of GitLab it
  isn't read.
- `cargo from user:NUMBER`: crates published with a token of this user of crates.io. The number is `user.id` in
  `https://crates.io/api/v1/users/LOGIN`. Whoever steals such a token gets through at once, and stolen tokens are much of
  what the hold is for: prefer the first if you can.
- `maven from GROUP`: this group and all below it, in each of the repositories. Maven Central gives a group only to who
  owns the domain or the account it is named after. Gradle's plugin portal looks at a plugin by hand, mostly only at its first
  version. So name a group of your own, never one that others have groups below, like `co.uk`.
- `github OWNER/* *`: the files of all releases of an owner on GitHub.

Whoever takes over that account, or a repository of it, gets through at once too. GitHub's owners are known by name: take
the line out before you give a name up. What was fetched meanwhile stays.

A line can also name a package and its version, for one that is urgent:

```
cargo serde 1.0.230
maven org.slf4j:slf4j-api 2.1.0
```

A name may end with `*`, and a version may be `*`. Anyone can publish a crate whose name starts with `our-`, so don't name
your own like that. A Gradle plugin is two packages: its marker, `ID:ID.gradle.plugin`, and what that names. The list is the
object `let-through` in the bucket:

```bash
wrangler r2 object put muztazh/let-through --remote --file FILE
```

It counts after 6 minutes at most. A crate's index in the cache may be from before that version: it is used for an hour, and
for 12 more it is given out once more while the new one is fetched. So if cargo doesn't see the version, or a CI job with a
lockfile that names it fails, run it again. That is so for the first version of a crate that muztazh sees from a publisher too, and the next ones come within
6 minutes. Who published a version is asked only if it is held and a line names a publisher of crates, once, and one crate a
second: crates.io allows no more. cargo doesn't wait for that: who asks first for an index with a new version of yours may not get
that version yet, and it comes 10 seconds later, or with many new crates at once after a minute or more. Its file waits for the
answer, and its question goes before those of indexes. It is a 502 and no 403 if there is none after 15 seconds, and the next try
goes on waiting for the same answer: cargo makes 4. So a first build with 180 new versions of yours takes three and a half
minutes longer, and the next one doesn't. A line on the list with the crate's name needs no question. A version of Maven Central's comes only once Google's copy has it: mostly
within 30 hours of its release, but in April 2026 that copy stood still for 3 weeks. A line that can't be read is named in the log, and the others count.

### Setting a client up

```bash
export MUZTAZH_URL=https://ADDRESS MUZTAZH_TOKEN=...
muztazh setup bazel
muztazh setup cargo
muztazh setup gradle
```

In a job of GitHub Actions there is no token to give it. It gets one, and leaves it in `MUZTAZH_TOKEN` for the job's next
steps, not for the rest of its own:

```yaml
permissions:
  contents: read
  id-token: write
env:
  MUZTAZH_URL: https://ADDRESS
steps:
  - run: muztazh setup cargo
  - run: cargo build --locked
```

`setup` asks first whether muztazh answers. If it doesn't, or there is no token, as in a pull request from a fork, the
client stays on the public registries, or is put back on them, and that isn't a failure. A token that isn't good is
one, and so is an address that can't be one. On GitHub, a job that has a token and does without muztazh gets a warning
on its page. So run it at the start of a CI job, and on your own machine once, and again in an outage and after it. A client
that is set up asks only muztazh, and needs `MUZTAZH_TOKEN` each time.

### With cargo

`setup` puts a block into `~/.cargo/config.toml`, between two lines that say so, and leaves the rest as it is. cargo now
gets everything it would take from crates.io through muztazh. Lockfiles don't change. If the file says something else
about crates.io already, that is an error, and the file isn't changed. It needs cargo 1.74 or later.

cargo keeps the crates of each registry in a folder of its own, and builds a dependency again when its folder changes. So
the first build after `setup` compiles all of them, and so does the first one back on crates.io, as in an outage. A CI job
that restores a `target` saved by another one needs both to use the same registry. One that restores all its crates too
gains nothing from muztazh, and loses time if they were saved from crates.io: cargo gets and builds them all again.

What asks crates.io itself has to name it now: `cargo publish --registry crates-io`, and so for `search`, `info`,
`login` and `owner`.

### With Gradle

`setup` writes `~/.gradle/init.d/muztazh.init.gradle`, over one that is there. It reads `MUZTAZH_URL` in each build,
and without that does nothing. Maven Central (from
[Google's copy of it](https://maven-central.storage-download.googleapis.com/index.html), because Central refuses
requests from Cloudflare's Workers), Google's repository and the plugin portal now come through muztazh, for every
build, whichever way it names them. Other repositories are
left alone. A plugin that `settings.gradle` itself uses still comes from the
portal directly, unless its `pluginManagement` lists repositories.

For anything else, the addresses are `/maven/central/`, `/maven/google/` and `/maven/gradle-plugins/`.

### With Bazel

`muztazh setup bazel` puts a block into `~/.bazelrc`, which every project of this user reads, and the addresses that it
rewrites into `~/.bazel-muztazh.cfg` beside it. Bazel then gets from muztazh its registry of modules, releases and
archives of GitHub, crates, Gradle's distributions and Maven's files. It needs Bazel 7 or later.

No file has the token: Bazel asks this program for it, and keeps the answer for half an hour. After a new token, `bazel
shutdown` makes it ask again. If the program is moved, run `setup` again. A 401 can also
mean that `MUZTAZH_TOKEN` isn't set: Bazel 7 and 8 don't say so.

Bazel uses one such file of addresses, and takes `~/.bazelrc` after the project's own. So a `--downloader_config` in a
project's `.bazelrc` doesn't count any more. One on the command line does, and one below the block in `~/.bazelrc`.

Bazel asks only muztazh for these addresses. To have it go on to the public ones whenever muztazh has no file for it, in an
outage, and also for a release that is held or a branch, copy `~/.bazel-muztazh.cfg`, add a second line for the same
addresses, as `rewrite github.com/(.*) github.com/$1` after the one for GitHub, and name the copy below the block:
`common --experimental_downloader_config=FILE`. Leave the line for `bcr.bazel.build` out of the copy: for its registry
Bazel 7 and 8 ask only the first address, and 9.4 tries that one for minutes before it goes on to the next.

From 8.2 on Bazel says that the option's name is deprecated. Versions before that know no other.

### Plain downloads

`/download/HOST/PATH` is a file of one of these hosts, and of no other:

| Host | What |
| --- | --- |
| `bcr.bazel.build` | Bazel's registry of modules. Which versions a module has is checked after 5 minutes, like an index, and what it says of one version after a day |
| `mirror.bazel.build`, `releases.bazel.build` | all files |
| `github.com` | `OWNER/REPO/releases/download/TAG/FILE`, and `OWNER/REPO/archive/…` as `.tar.gz` or `.zip`, of a tag, or of a commit by its number. A branch, or `HEAD`, is a 403 that says so: it changes |
| `services.gradle.org` | `distributions/FILE` |

### Where an answer came from

Each has it in `x-cache`, and the log names it with the client: `edge` (Cloudflare's cache: an index may be 13 hours old), `hit` (R2), `miss`
(fetched now), `checked` (it was in R2, and upstream says it is current), `old` (it
was in R2, and upstream is asked behind the answer) or `stale` (it was in R2, and upstream doesn't answer).

### Metrics

Each `GET` and `HEAD` of a client is a line in Cloudflare's Analytics Engine, in the dataset `muztazh`, for 3 months. In a busy
minute Cloudflare keeps only some of them, and says in `_sample_interval` how many each stands for. So a single refusal may be
missing here: the Worker's log has them all.
Only in Cloudflare's own numbers are `/healthz`, requests without a good token, and all of them while there is no list of
tokens to check them with.

| Column | What |
| --- | --- |
| `blob1` | the client's name |
| `blob2` | `GET` or `HEAD` |
| `blob3` | the registry: `crates`, `central`, `google`, `gradle-plugins`, the host of a plain download, or `-` for any other path |
| `blob4` | the status: 403 is a version that is held, or a branch on GitHub, 502 a registry that failed, was too slow or sent a wrong file, 500 a fault here |
| `blob5` | where the answer came from, as in `x-cache`, or `-` |
| `double1` | milliseconds from the request until the answer began |
| `double2` | the bytes of the answer. 0 for a `HEAD`, for a file whose registry doesn't say, and for checksums, `config.json` and errors that muztazh writes itself |

What each registry's requests found in the last day, by its
[SQL API](https://developers.cloudflare.com/analytics/analytics-engine/sql-api/):

```sql
SELECT blob3 AS registry, blob4 AS status, blob5 AS cache, SUM(_sample_interval) AS requests,
  SUM(_sample_interval * double2) AS bytes, quantileExactWeighted(0.95)(double1, _sample_interval) AS ms_95
FROM muztazh WHERE timestamp > NOW() - INTERVAL '1' DAY
GROUP BY registry, status, cache ORDER BY requests DESC
```

### On this machine

`cd worker && wrangler dev` runs it with an R2 that is a directory. It needs a list of tokens there too:
`wrangler r2 object put muztazh/tokens --local --file FILE`.

## What it promises

- A package file whose checksum isn't the one its registry publishes is never kept, or sent to its end, nor is one
  that was cut off or has no published checksum: the answer is a 502. Plain downloads are the exception: see the limits.
- Requests for the same file at the same time are one request upstream, but for the slow ones below.
- While upstream is down, what is here is still served: a package file always, an index for at most 7 days after its
  last check. "No such file" from a Maven repository is kept too, for at most a day, because builds ask one repository
  after another. A registry counts as down when it fails, or hasn't begun its answer after 5 seconds.
- A package file that is here is served by its hash even after its registry has removed it. By its version alone it is
  a 404 once the index no longer has it.
- A file that isn't in R2 after 8 seconds is sent while it arrives, all but its last 64 KB, which wait for the checksum.
  If it doesn't fit, or the file is cut off, the client's download ends early, and that is an error to it: it has to
  start again, not go on from where it was. Each client that waited has such a file fetched for itself, until R2 has it.

## Limits

- Lists of versions have no checksum that is sure to be of the same version of the list. One is checked against the
  header of its own answer when there is one, and otherwise only for being such a list.
- Nothing is ever deleted. [docs/design.md](docs/design.md) says how to take a file out by hand ("To take out a file").
- Many plain downloads have no checksum that muztazh could check: GitHub's archives, and more than half of the release
  files on GitHub that were looked at, Bazel's own and `uv` among them. Of these it refuses only a web page in place of a
  file, and one that is cut off. The first copy stays, and Bazel compares it with the hash that its build names. If that
  says that a copy is wrong, delete it from the bucket, and it is gone for every client an hour later, or a day later for
  what Bazel's registry says of one version: `wrangler r2 object delete muztazh/download/HOST/PATH --remote`. PATH has `/`
  and `+` there, and not `%2F` and `%2B`.
- A tag on GitHub that is moved (`v4`, `stable`), and a release file that is replaced under the same tag (`nightly`), stay
  here as they were first fetched. Deleting one from the bucket, as above, gets the new one, but a
  release file only once it is 3 days old, or on the `let-through` list.
- GitHub's archives have no date, so they aren't held, and no length, so one over 32 MB isn't kept: it is an error, or,
  if it takes longer than 8 seconds, fetched for each client again.
- Google's lists of all its packages (`master-index.xml`, `group-index.xml`), which Android Studio reads, aren't served.
- A file that its registry sends more slowly than about 2.5 MB a second, over the first two minutes, may never get into
  R2. Clients still get it, each from its registry.
- No file is over 2 GB.
- `muztazh setup` trusts the certificates that browsers trust, and not a company's own. Behind a proxy that reads
  everything, it leaves each client on the public registries.

## License

[FSL-1.1-ALv2](LICENSE-FSL.md).
