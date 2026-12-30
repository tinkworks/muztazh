# muztazh

Fetches packages from public registries once, checks them, and serves them to every build.

A prototype: a Cloudflare Worker that serves Rust crates and Maven repositories. Bazel's other downloads, Python, npm
and Go are planned ([docs/design.md](docs/design.md)). It is not deployed anywhere.

## On Cloudflare

```bash
cargo run -p muztazh-worker-build
```

packs the Worker into `target/cloudflare/`, where `worker/wrangler.toml` looks. What it needs on Cloudflare:

- An R2 bucket named `muztazh`, for the files, the indexes and the list of tokens.
- A route for the whole of the address that clients use, set to **fail closed**. Failing open, Cloudflare would leave
  the Worker out when one of its limits is reached.
- "Always Use HTTPS" on, or a client with an `http://` address sends its token unencrypted.

### Tokens

Every request needs a token. Give every repository's CI, every builder and every machine its own:

```bash
muztazh token add example/app-ci --tokens FILE --days 90
muztazh token list --tokens FILE
muztazh token remove example/app-ci --tokens FILE
```

`add` prints the token this once: the file has a line `name sha256 last-day` for each client. The Worker reads that
file as the object `tokens` in the bucket, so each change is put there:

```bash
wrangler r2 object put muztazh/tokens --remote --file FILE
```

From then on a new token works, and a withdrawn one doesn't, after 10 seconds at most. If the object is gone, broken
or can't be read, the Worker goes on with the list it had until that is an hour old, and then answers 503. So deleting
it withdraws nobody at once: use `remove`, for each client.

A changed file keeps its owner and mode, but not an access list. A link to the file is refused.

### New versions wait 3 days

A version of a crate or of a Maven package is let through 3 days after it was published, and a file of a release on
GitHub 3 days after it was uploaded. Until then cargo and Gradle don't pick it, and a build that names it fails with a 403 that says until when. cargo shows that text. Gradle shows
only the address; ask for it with a token to see the text.

In crates' index such a version is marked as yanked, so `cargo update --precise` and `cargo install --version` say that
it was, though its author did no such thing.

To let a version through at once, put it on a list, a line for each:

```
cargo serde 1.0.230
cargo our-* *
maven org.slf4j:slf4j-api 2.1.0
github tinkworks/* *
```

A name may end with `*`, and a version may be `*`. Anyone can publish a crate whose name starts with `our-`, so name
each of your own if you can. A Gradle plugin is two packages, and needs a line for each: its marker,
`ID:ID.gradle.plugin`, and what that names. The list is the object `let-through` in the bucket:

```bash
wrangler r2 object put muztazh/let-through --remote --file FILE
```

It counts after 6 minutes at most. A line that can't be read is named in the log, and the others count.

### With cargo

In `~/.cargo/config.toml`, with the Worker's address:

```toml
[source.crates-io]
replace-with = "muztazh"

[registries.muztazh]
index = "sparse+https://ADDRESS/cargo/index/"
credential-provider = "cargo:token"
```

`cargo` sends its token from `CARGO_REGISTRIES_MUZTAZH_TOKEN` or `cargo login --registry muztazh`. It now gets
everything it would take from crates.io through muztazh. Lockfiles don't change.

### With Gradle

```bash
muztazh setup gradle
export MUZTAZH_URL=https://ADDRESS MUZTAZH_TOKEN=...
```

The first writes `~/.gradle/init.d/muztazh.init.gradle`, over one that is there. Maven Central, Google's repository
and the plugin portal now come through muztazh, for every build, whichever way it names them. Other repositories are
left alone. A plugin that `settings.gradle` itself uses still comes from the
portal directly, unless its `pluginManagement` lists repositories.

For anything else, the addresses are `/maven/central/`, `/maven/google/` and `/maven/gradle-plugins/`.

### With Bazel

Put this into `muztazh.cfg`, with your address, and `common --downloader_config=muztazh.cfg` into `.bazelrc`:

```
rewrite bcr.bazel.build/(.*) https://ADDRESS/download/bcr.bazel.build/$1
rewrite (mirror|releases).bazel.build/(.*) https://ADDRESS/download/$1.bazel.build/$2
rewrite github.com/([^/]+/[^/]+/(?:releases/download|archive)/.*) https://ADDRESS/download/github.com/$1
rewrite services.gradle.org/(distributions/.*) https://ADDRESS/download/services.gradle.org/$1
rewrite static.crates.io/crates/([^/]+)/([^/]+)/download https://ADDRESS/cargo/crates/$1/$1-$2.crate
rewrite static.crates.io/crates/([^/]+)/([^/]+\.crate) https://ADDRESS/cargo/crates/$1/$2
rewrite repo1?.maven(?:.apache)?.org/maven2/(.*) https://ADDRESS/maven/central/$1
rewrite maven.google.com/(.*) https://ADDRESS/maven/google/$1
rewrite dl.google.com/dl/android/maven2/(.*) https://ADDRESS/maven/google/$1
rewrite plugins.gradle.org/m2/(.*) https://ADDRESS/maven/gradle-plugins/$1
```

The token goes into `~/.netrc`, as `machine ADDRESS login token password TOKEN`.

### Plain downloads

`/download/HOST/PATH` is a file of one of these hosts, and of no other:

| Host | What |
| --- | --- |
| `bcr.bazel.build` | Bazel's registry of modules. All of it is checked after 5 minutes, like an index |
| `mirror.bazel.build`, `releases.bazel.build` | all files |
| `github.com` | `OWNER/REPO/releases/download/TAG/FILE`, and `OWNER/REPO/archive/…` as `.tar.gz` or `.zip`, but not of a branch |
| `services.gradle.org` | `distributions/FILE` |

### Where an answer came from

Each has it in `x-cache`, and the log names it with the client: `edge` (Cloudflare's cache), `hit` (R2), `miss`
(fetched now), `checked` (it was in R2, and upstream says it is current) or `stale` (it was in R2, and upstream
doesn't answer).

### On this machine

`cd worker && wrangler dev` runs it with an R2 that is a directory. It needs a list of tokens there too:
`wrangler r2 object put muztazh/tokens --local --file FILE`.

## What it promises

- A package file whose checksum isn't the one its registry publishes is never kept, or sent to its end, nor is one
  that was cut off or has no published checksum: the answer is a 502.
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
- Nothing is ever deleted.
- Of a plain download the first copy is the one that stays. GitHub's archives have no checksum and no date: they aren't
  compared with anything, aren't held, and can't be over 32 MB. Bazel compares each file with the hash its build names.
- Google's lists of all its packages (`master-index.xml`, `group-index.xml`), which Android Studio reads, aren't served.
- A file that its registry sends more slowly than about 2.5 MB a second, over the first two minutes, may never get into
  R2. Clients still get it, each from its registry.
- No file is over 2 GB.

## License

[FSL-1.1-ALv2](LICENSE-FSL.md).
