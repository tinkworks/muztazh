# muztazh

Fetches packages from public registries once, checks them, and serves them to every build.

A prototype. It serves Rust crates and Maven repositories; Bazel's other downloads, Python, npm and Go are planned
([docs/design.md](docs/design.md)). It is not deployed anywhere.

## Try it

```bash
cargo run -- serve --dir ~/.cache/muztazh
```

In `~/.cargo/config.toml`:

```toml
[source.crates-io]
replace-with = "muztazh"

[registries.muztazh]
index = "sparse+http://127.0.0.1:8080/cargo/index/"
credential-provider = "cargo:token"
```

`cargo` now gets everything it would take from crates.io through muztazh. Lockfiles don't change.

The log has a line for each request, with where the answer came from: `miss` (fetched now), `hit` (it was here),
`checked` (upstream says it is current) or `stale` (upstream doesn't answer, or what it sent couldn't be stored).
Answers carry the same word in `x-cache`.

## With Gradle

```bash
muztazh setup gradle
export MUZTAZH_URL=http://127.0.0.1:8080
```

The first writes `~/.gradle/init.d/muztazh.init.gradle`, over one that is there. Maven Central, Google's repository
and the plugin portal now come through muztazh, for every build, whichever way it names them. Other repositories are
left alone. `MUZTAZH_TOKEN` is sent if it is set. A plugin that `settings.gradle` itself uses still comes from the
portal directly, unless its `pluginManagement` lists repositories.

For anything else, the addresses are `/maven/central/`, `/maven/google/` and `/maven/gradle-plugins/`.

## With Bazel

`bazel fetch --downloader_config=muztazh.cfg` sends downloads of crates and Maven files here, with this file:

```
rewrite static.crates.io/crates/([^/]+)/([^/]+)/download http://127.0.0.1:8080/cargo/crates/$1/$1-$2.crate
rewrite static.crates.io/crates/([^/]+)/([^/]+\.crate) http://127.0.0.1:8080/cargo/crates/$1/$2
rewrite repo1?.maven(?:.apache)?.org/maven2/(.*) http://127.0.0.1:8080/maven/central/$1
rewrite maven.google.com/(.*) http://127.0.0.1:8080/maven/google/$1
rewrite dl.google.com/dl/android/maven2/(.*) http://127.0.0.1:8080/maven/google/$1
rewrite plugins.gradle.org/m2/(.*) http://127.0.0.1:8080/maven/gradle-plugins/$1
```

## With tokens

An address other people can reach needs `--tokens FILE`, or it won't start. Give every repository's CI, every builder
and every machine its own token:

```sh
muztazh token add example/app-ci --tokens FILE --days 90
muztazh token list --tokens FILE
muztazh token remove example/app-ci --tokens FILE
```

`add` prints the token this once: the file has a line `name sha256 last-day` for each client. A running server reads the
file again within seconds, so a withdrawn token stops working without a restart. The log names the client of each
request.

While the file is broken, gone or unreadable, the server says so in its log and goes on with the tokens it had. So
deleting the file withdraws nobody: use `remove`, for each client. A changed file keeps its owner and mode, but not an
access list. A link to the file is refused. A server with no token left refuses everyone, and doesn't start again
until there is one.

`--url` is the address clients use, when it isn't the one after `--listen`. cargo is told to fetch crate files, and to
send its token, there. With `--listen 0.0.0.0:…` it is needed.

cargo sends its token from `CARGO_REGISTRIES_MUZTAZH_TOKEN` or `cargo login --registry muztazh`.

## Behind Cloudflare

`edge/` is a Cloudflare Worker, in Rust. It checks the token of each request before Cloudflare's cache is asked, so a
flood of requests without one ends there. It is tested in Cloudflare's runtime on this machine, and not deployed yet.

```bash
cargo run -p muztazh-edge-build
```

packs it into `target/edge-worker/`, where `edge/wrangler.toml` looks. What it needs on Cloudflare:

- A token of its own: `muztazh token add edge --tokens FILE --days 3650`, given to the Worker as the secret
  `EDGE_TOKEN`, and `muztazh serve --edge edge`. When it ends or is withdrawn, the Worker lets nobody through after an
  hour.
- A route for the whole of the address that clients use, `--url`, set to **fail closed**. Failing open, Cloudflare would
  leave the Worker out on an error, and hand out what is in its cache without a token.
- "Always Use HTTPS" on, or a client with an `http://` address sends its token unencrypted.
- The server behind that address through a tunnel, without a public address of its own.

A token that is withdrawn, or new, counts everywhere after 15 seconds at most, and on the server after 5. While the
server gives the Worker no answer within 3 seconds, the Worker goes on with the tokens it had until they are an hour
old, for what is in the cache: package files for as long as the cache has them, and indexes for 5 minutes.

## What it promises

- A package file whose checksum isn't the one its registry publishes is never kept, or sent to its end, nor is one
  that was cut off or has no published checksum: the answer is a 502.
- Requests for the same file at the same time are one request upstream.
- A file that takes over 2 seconds is sent while it arrives, all but its last 64 KB, which wait for the checksum. If it
  doesn't fit, or the file is cut off, the client's download ends early, and that is an error to it: it has to start
  again, not go on from where it was.
- Nothing is sent before the end of a file of 64 KB or less, or one whose registry doesn't say how long it is, nor to a
  `HEAD` or `Range` request.
- While upstream is down, what is here is still served: a package file always, an index for at most 7 days after its
  last check (`--stale-limit`). "No such file" from a Maven repository is kept too, for at most a day,
  because builds ask one repository after another.
- A package file that is here is served even after its registry has removed it.

## Limits

- Lists of versions have no checksum that is sure to be of the same version of the list. One is checked against the
  header of its own answer when there is one, and otherwise only for being such a list.
- Nothing is ever deleted: the directory grows.
- Google's lists of all its packages (`master-index.xml`, `group-index.xml`), which Android Studio reads, aren't served.
- TLS is left to what is in front of it.

## License

[FSL-1.1-ALv2](LICENSE-FSL.md).
