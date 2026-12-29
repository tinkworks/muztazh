# muztazh

Fetches packages from public registries once, checks them, and serves them to every build.

A prototype. It serves Rust crates as a Cloudflare Worker, and Maven repositories as a server that is to become part
of the Worker. Bazel's other downloads, Python, npm and Go are planned ([docs/design.md](docs/design.md)). It is not
deployed anywhere.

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

### Where an answer came from

Each has it in `x-cache`, and the log names it with the client: `edge` (Cloudflare's cache), `hit` (R2), `miss`
(fetched now), `checked` (it was in R2, and upstream says it is current) or `stale` (it was in R2, and upstream
doesn't answer).

### On this machine

`cd worker && wrangler dev` runs it with an R2 that is a directory. It needs a list of tokens there too:
`wrangler r2 object put muztazh/tokens --local --file FILE`.

## The server for Maven

```bash
cargo run -- serve --dir ~/.cache/muztazh
```

An address other people can reach needs `--tokens FILE`, or it won't start. It reads the file again within seconds.
While the file is broken, gone or unreadable, it says so in its log and goes on with the tokens it had.

### With Gradle

```bash
muztazh setup gradle
export MUZTAZH_URL=http://127.0.0.1:8080
```

The first writes `~/.gradle/init.d/muztazh.init.gradle`, over one that is there. Maven Central, Google's repository
and the plugin portal now come through muztazh, for every build, whichever way it names them. Other repositories are
left alone. `MUZTAZH_TOKEN` is sent if it is set. A plugin that `settings.gradle` itself uses still comes from the
portal directly, unless its `pluginManagement` lists repositories.

For anything else, the addresses are `/maven/central/`, `/maven/google/` and `/maven/gradle-plugins/`.

### With Bazel

`bazel fetch --downloader_config=muztazh.cfg` sends downloads of crates and Maven files here, with this file. The
first two lines need the Worker's address:

```
rewrite static.crates.io/crates/([^/]+)/([^/]+)/download https://ADDRESS/cargo/crates/$1/$1-$2.crate
rewrite static.crates.io/crates/([^/]+)/([^/]+\.crate) https://ADDRESS/cargo/crates/$1/$2
rewrite repo1?.maven(?:.apache)?.org/maven2/(.*) http://127.0.0.1:8080/maven/central/$1
rewrite maven.google.com/(.*) http://127.0.0.1:8080/maven/google/$1
rewrite dl.google.com/dl/android/maven2/(.*) http://127.0.0.1:8080/maven/google/$1
rewrite plugins.gradle.org/m2/(.*) http://127.0.0.1:8080/maven/gradle-plugins/$1
```

## What it promises

- A package file whose checksum isn't the one its registry publishes is never kept, or sent to its end, nor is one
  that was cut off or has no published checksum: the answer is a 502.
- Requests for the same file at the same time are one request upstream.
- While upstream is down, what is here is still served: a package file always, an index for at most 7 days after its
  last check. "No such file" from a Maven repository is kept too, for at most a day, because builds ask one repository
  after another.
- A package file that is here is served by its hash even after its registry has removed it. By its version alone it is
  a 404 once the index no longer has it.
- The server sends a file that takes over 2 seconds while it arrives, all but its last 64 KB, which wait for the
  checksum. If it doesn't fit, or the file is cut off, the client's download ends early, and that is an error to it:
  it has to start again, not go on from where it was. The Worker sends a file only when all of it is in R2.

## Limits

- Lists of versions have no checksum that is sure to be of the same version of the list. One is checked against the
  header of its own answer when there is one, and otherwise only for being such a list.
- Nothing is ever deleted.
- Google's lists of all its packages (`master-index.xml`, `group-index.xml`), which Android Studio reads, aren't served.
- TLS is left to what is in front of the server.

## License

[FSL-1.1-ALv2](LICENSE-FSL.md).
