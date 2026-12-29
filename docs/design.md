# Design

Status: **proposed on 2026-12-28, waiting for the owner.** The crates format exists as a local prototype. Nothing is
deployed, and no repository, account or cloud resource has been made.

## The recommendation

One Rust program on one Fly machine in `iad`, with its files on a Fly volume, and CloudFront in front of it for
everyone outside Fly. mek and grotz reach it over Fly's private network, where traffic within a region is free. Every
request needs a token. Formats come one at a time: crates, Maven, plain downloads for Bazel, Python, npm, Go.

S3 is not in the first version. It becomes the store when the kept files pass about 50 GB (see [Where files
live](#where-files-live)).

## Who needs what

Read from both repositories on 2026-12-28.

| | How it fetches today | What it needs from here |
| --- | --- | --- |
| mek's jobs | A fetch phase with the network on, then the command runs offline. What it fetched is packed and kept in a bucket for each repository, so a changed lockfile downloads everything again | crates, Maven and Bazel's downloads close by. No secret may be on the job's machine |
| mek's boxes | `--net registries` allows 13 package hosts through mek's own proxy | One host in place of 13, later |
| grotz | Nothing: its actions have no network. Whoever builds on it (a laptop, CI, mek) fetches first, with Bazel | Bazel's downloads: crates, Maven files, archives, toolchains |

Crates come first because both need them most. The three projects grotz's README measures (rust-build, mek, waaagh)
are all Rust. simee's build files and lockfiles name 1,180 packages by the crates.io index and 256 files on PyPI;
mek's docs count 474 Maven artifacts for simee's Android build.

mek's cache plan (`docs/caches.md` there) already has a store for *tool binaries*, checked by mek. This service is
for *packages* and doesn't replace it.

## How it works

```
laptop, GitHub runner ──> CloudFront ──┐
                                       ├──> muztazh on Fly (iad) ──> crates.io, Maven Central, ...
mek's jobs, grotz's builds in iad ─────┘    volume: blobs by SHA-256
         (private network)
```

- **Files that never change** (a crate, a jar, a wheel) are kept under their SHA-256 and sent with
  `immutable`. The blob gets its name only after all of it is written, hashed and synced.
- **Indexes** (which versions exist) are kept 5 minutes, then checked upstream with `If-None-Match`.
- **One fetch for many.** Requests for the same file at the same time wait for one download. It goes on if the
  client that started it leaves. CloudFront does the same at each edge.
- **Nothing unchecked is sent.** The whole file is fetched and compared before its first byte goes out. For a large
  file this delays the first byte, and CloudFront gives up after a set time. So large files (Maven, Bazel) will be
  sent while they arrive, holding back the last piece until the hash is right. That is not built.

### Checksums

| Format | What the file is checked against |
| --- | --- |
| Crates | `cksum` in the index |
| Maven | the `.sha512`, `.sha256` or `.sha1` beside the file. Maven Central has no `.sha256` for older files (junit 4.13.2: 404), so SHA-1 is all there is for those |
| npm | `dist.integrity` in the package's document |
| Python | the hash in the simple API |
| Go | the sum database. `go` checks it too, and its requests to the database go through here |
| Plain downloads | nothing is published. The first copy's hash is kept, a later one that differs is refused, and Bazel checks its own |

### When upstream is down

Files that are here keep being served. An index past its 5 minutes is served as it was, for at most 7 days, marked
`x-cache: stale`. A file or index that isn't here is a 502, never a 404: a client must not conclude that a
package is gone.

### Who may ask

- **Closed.** Every request needs a token; the server refuses to start on a public address without them. An open
  proxy would pay for strangers' downloads.
- One token for each kind of client. The server keeps SHA-256s of them, not the tokens.
- Clients send tokens in three ways (cargo: the bare header; npm: `Bearer`; the rest: `Basic`). All three work.
- **CloudFront removes `Authorization` from a `GET` unless told otherwise, and a cached file never reaches the
  server.** So the token has to be checked at the edge, by a CloudFront Function with the hashes in its key-value
  store. Until that exists, answers to a token are marked `private`, which CloudFront doesn't cache.
- **mek's jobs hold no secret.** `mek job` adds the token from outside the command, as it does for grotz's key.

### Private and public names

A private package name must never be looked up on a public registry, where a stranger could register it.

- Each registry has its own path (`/cargo/`, `/maven/central/`, `/npm/`). Nothing merges two into one list,
  so a public package can never win over a private one here.
- A list of private names and prefixes is refused before any request leaves. Not built.
- Hosting private packages is out of scope for now.
- The upstream addresses are fixed in the configuration. A client can't name a host, and redirects are errors unless
  the format lists the target. Plain downloads get a list of allowed hosts.

## How clients are set up

| Client | Setting |
| --- | --- |
| cargo | `~/.cargo/config.toml`: `source.crates-io.replace-with`. Lockfiles don't change (tested) |
| Bazel | `--downloader_config=FILE` with a `rewrite` line or two for each host (README; tested by hand); the token from `~/.netrc` or `--credential_helper` (not tested) |
| Gradle | an init script in `~/.gradle/init.d` that replaces the repositories' addresses |
| uv | `UV_DEFAULT_INDEX`, and `~/.netrc`. Its lockfile records the index's address: to be tested before promising no change |
| npm | `registry=` in `~/.npmrc` |
| Go | `GOPROXY`, and `~/.netrc` |

Only cargo's and Bazel's rows have been tried.

`config.json` tells cargo one address for the files. Through `mek job` the address is another than through CloudFront,
so the server will take a list of its own addresses and answer with the one that was asked. Not built.

## Choices

### Where files live

| | Fly volume | S3 behind CloudFront |
| --- | --- | --- |
| Price of keeping a GB | higher | about a sixth |
| To mek and grotz in `iad` | free, same region | through CloudFront, billed past its free allowance |
| If the machine is lost | the cache is empty and fills again | files stay, and can be served while Fly is down |
| Work to build | done | signing, a second path for files, private access |

A cache can always be filled again, so the volume's weakness costs time, not data. simee's whole Android
repository cache was 5.9 GB packed, so 20 GB is a sensible start.

### Language

Rust. The template, the checks and mek are Rust, and mek could link a format's code. grotz's proxy is Go, but nothing
in it would be shared.

## How it is tested

- Each format has a test that runs the **real client** with an empty home against muztazh, and muztazh against a
  registry on the same machine that counts requests. It runs in CI without the internet.
- The proof of caching: the second client builds while the registry is down, and the count hasn't moved.
- The same tests cover a wrong hash, a file cut off halfway, 40 requests at once, an upstream that is down, and a
  missing token.
- By hand, before a release: a real project's lockfile against the real registry. On 2026-12-28, mek's `Cargo.lock`
  (399 crates) with `cargo fetch --locked`: the first run was 782 misses, the second, from an empty cargo home, 782 hits.

## Order

1. Crates (prototype done), and Bazel's use of them.
2. Maven: Central, Google, the Gradle plugin portal; sending while fetching.
3. Plain downloads from a list of hosts, for Bazel's archives and toolchains.
4. Python, npm, Go.

Before the first deploy: a size limit that drops the files used longest ago, the edge token check, and metrics.
