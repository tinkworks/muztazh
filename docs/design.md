# Design

Status: **approved on 2026-12-29.** The crates and Maven formats exist as a prototype. Nothing is deployed, and of
what follows, the object store, the edge token check, `muztazh setup` for all but Gradle and the hold on new versions
are not built.

## The design

One Rust program on a Fly machine in `iad`, with its files in Cloudflare R2, and Cloudflare in front of it for
everyone outside Fly. No AWS service is used. mek and grotz reach the program over Fly's private
network, where traffic within a region is free. Every request needs a token. Formats come one at a time: crates,
Maven, plain downloads for Bazel, Python, npm, Go.

It serves CI, builders and developers' machines, for every repository under active development. If it is down, builds
use the public registries.

## Who needs what

Read from both repositories on 2026-12-28.

| | How it fetches today | What it needs from here |
| --- | --- | --- |
| mek's jobs | A fetch phase with the network on, then the command runs offline. What it fetched is packed and kept in a bucket for each repository, so a changed lockfile downloads everything again | crates, Maven and Bazel's downloads close by. No secret may be on the job's machine |
| mek's boxes | `--net registries` allows 13 package hosts through mek's own proxy | One host in place of 13, later |
| GitHub Actions | Each run downloads from the public registries, or restores a cache kept for its repository | One cache for all repositories, through Cloudflare |
| Developers' machines | From the public registries | The same, with a token for each machine |
| grotz | Nothing: its actions have no network. Whoever builds on it (a laptop, CI, mek) fetches first, with Bazel | Bazel's downloads: crates, Maven files, archives, toolchains |

Crates come first because both need them most. The three projects grotz's README measures (rust-build, mek, waaagh)
are all Rust. simee's build files and lockfiles name 1,180 packages by the crates.io index and 256 files on PyPI;
mek's docs count 474 Maven artifacts for simee's Android build.

mek's cache plan (`docs/caches.md` there) already has a store for *tool binaries*, checked by mek. This service is
for *packages* and doesn't replace it.

## How it works

```
laptop, GitHub runner ──> Cloudflare ──┐
                                       ├──> muztazh on Fly (iad) ──> crates.io, Maven Central, ...
mek's jobs, grotz's builds in iad ─────┘         │
         (private network)                       └──> R2: blobs by SHA-256
```

- **Files that never change** (a crate, a jar, a wheel) are kept under their SHA-256 and sent with
  `immutable`. The blob gets its name only after all of it is written, hashed and synced.
- **Indexes** (which versions exist) are kept 5 minutes, then checked upstream with `If-None-Match`.
- **One fetch for many.** Requests for the same file at the same time wait for one download. It goes on if the
  client that started it leaves.
- **Nothing unchecked is sent whole.** A file that arrives within 2 seconds is compared before its first byte goes
  out, and a wrong one is a 502. A larger or slower one is sent while it arrives, because clients and the edge give up
  on an answer that doesn't begin. Its last 64 KB wait until the hash is right. If it isn't, the connection ends early:
  the client has less than the `Content-Length` it was told, which is an error to it, and nothing is kept. Such an
  answer has no `ETag` or `Accept-Ranges`, so that a client doesn't join what came to the rest of a later answer. One
  that asks for the rest all the same is only saved by its own checksum.

### Checksums

| Format | What the file is checked against |
| --- | --- |
| Crates | `cksum` in the index |
| Maven | for a plugin's files, the SHA-256 in the address that the plugin portal sends on to. For the rest, the SHA-1 in the header of Maven Central's answer, or else the first of `.sha1`, `.sha256` and `.sha512` beside the file. SHA-1 is the one that every file has (junit 4.13.2 has no `.sha256`). It finds a damaged file; against a forged one, a build needs hashes of its own, as in Gradle's `verification-metadata.xml` |
| npm | `dist.integrity` in the package's document |
| Python | the hash in the simple API |
| Go | the sum database. `go` checks it too, and its requests to the database go through here |
| Plain downloads | nothing is published. The first copy's hash is kept, a later one that differs is refused, and Bazel checks its own |

### When upstream is down

Files that are here keep being served. An index past its 5 minutes is served as it was, for at most 7 days, marked
`x-cache: stale`. A file or index that isn't here is a 502, never a 404: a client must not conclude that a
package is gone. The one exception is a 404 that a Maven repository gave less than a day ago: builds ask one repository
after another, so without it one that is down would stop them all.

### Who may ask

- **Closed.** Every request needs a token; the server refuses to start on a public address without them. An open
  proxy would pay for strangers' downloads.
- The server keeps SHA-256s of the tokens, not the tokens.
- Clients send tokens in three ways (cargo: the bare header; npm: `Bearer`; the rest: `Basic`). All three work.
- **A cached file never reaches the server**, so the token is checked at the edge, by a Cloudflare Worker with the
  same hashes, before the cache is asked. Answers to a client that comes without the Worker are marked `private`, which
  a shared cache must not keep.
- **mek's jobs hold no secret.** `mek job` adds the token from outside the command, as it does for grotz's key.
- **Pull requests from forks get no token**, because GitHub gives them no secrets. They use the public registries.

- **Everything that uses muztazh has a token of its own**: every repository's CI, every builder and every machine. A
  token has a name and a last day, is shown once, and is withdrawn alone, without a restart (`muztazh token`). The log
  names the client of every request.

### Cloudflare in front

Decided on 2026-12-29, in place of CloudFront. The Worker is built and tested in Cloudflare's runtime (`workerd`);
nothing is deployed.

- It protects from floods of requests. One without a good token ends there, and never reaches the server. Only
  `/healthz` needs none, and the cache keeps its answer for 5 seconds.
- The server has no public address to go around it by: it opens a tunnel out to Cloudflare.
- The Worker (`edge/`) checks the token, takes it off the request, and only then asks the cache. It asks with a token
  of its own, and names the client by the hash of the client's token. The server looks that hash up again. So whatever
  isn't in the cache follows a withdrawal within 5 seconds, and the log names the client.
- **The list of tokens** is a page of the server that only the Worker's token opens: hashes and last days, no names.
  The Worker keeps it 5 seconds, and so does Cloudflare's cache, so that a flood of made-up tokens is one request in 5
  seconds from each of Cloudflare's places. With the 5 seconds between two looks at the file, a withdrawal takes 15 at
  most: the server says when it made the list, and the Worker counts from then, wherever the list lay in between. One
  that is 10 seconds old is used only if the server doesn't give a newer one within 3 seconds, and then for up to 10
  more before it has to answer again. A single slow answer is enough for that, and after a quiet time that list may be
  as old as an hour. If the server's clock is ahead, a withdrawal takes up to 5 seconds longer. The other choice was
  Workers KV: one more store, a Cloudflare credential on the server, and up to a minute.
- Without the server the Worker uses its last list until that is an hour old, so that what is in the cache is still
  served. After that, or without a list, it answers 503, never 401 or 404. Indexes are in the cache for 5 minutes, so a
  build that starts from nothing soon needs the public registries.
- A file that is still arriving, and so isn't checked yet, is `private` for the Worker too: the cache gets it the next
  time.
- On the plans below Enterprise its cache holds files up to 512 MB. Larger ones come from R2 or the server each time.
- **To be tested when it is deployed**, because `workerd` has no cache: that a second request is a hit, that the list
  is kept for 5 seconds and no longer, with the server gone too, and how the cache answers ranges.

### When muztazh is down

Bazel can try the public address after a rewritten one. cargo, Gradle, npm and uv ask only the address in their
configuration. So `muztazh setup` will ask `/healthz` first, and turn a client's configuration on only if it gets an
answer (not built: `setup gradle` asks nothing, and `MUZTAZH_URL` turns it on); otherwise the client keeps the public
registries. A build that has started when muztazh goes down still fails. Lockfiles hold checksums, so it doesn't
matter to a locked build which of the two a file came from.

### New versions are held for 3 days

A version is hidden until 3 days after it was published, because most malicious releases are found within days.

- The index is where it is hidden: a client that resolves versions then picks an older one. Each line of crates.io's
  index has the time (`pubtime`). npm, PyPI and Go's proxy have one too. Maven's metadata has none for each version, so
  the `Last-Modified` of the version's `.pom` has to do. To be tested.
- A list of names and versions is let through at once: urgent fixes, and packages of our own.
- A lockfile that already names a held version fails, with an answer that names the version and when it is let through.
  It must not look like a missing package.
- It guards updates made through muztazh, and isn't a wall: a build that uses the public registries isn't held.
- An unknown publishing time counts as held only if muztazh first saw the version less than 3 days ago.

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
| Gradle | `muztazh setup gradle` writes an init script into `~/.gradle/init.d` that replaces the repositories' addresses (tested) |
| uv | `UV_DEFAULT_INDEX`, and `~/.netrc`. Its lockfile records the index's address: to be tested before promising no change |
| npm | `registry=` in `~/.npmrc` |
| Go | `GOPROXY`, and `~/.netrc` |

Only cargo's, Bazel's and Gradle's rows have been tried.

`config.json` tells cargo one address for the files. Through `mek job` the address is another than through Cloudflare,
so the server will take a list of its own addresses and answer with the one that was asked. Not built.

## Choices

### Where files live

In R2. Its transfer out is free, so a file that the edge doesn't hold costs only Fly's transfer. Files outlive the
machine, and a second machine can use the same store. The other choices were a Fly volume (nothing to build, but
one machine's disk, and several times the price for a GB) and S3 (a second AWS service).

The machine's disk stays as a small cache of files used lately, which is what the prototype has now. A file is hashed
before it is stored, and again when it comes back from R2. If R2 doesn't answer, the file is fetched from upstream.

### Cost

There is an alarm on the month's expected cost, and no limit that turns clients away.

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
2. Maven: Central, Google, the Gradle plugin portal and sending while fetching (prototype done).
3. What the first deploy needs: R2, a size limit on the machine's disk, the edge token check (built), the hold on new
   versions, `muztazh setup`, metrics and the cost alarm.
4. Plain downloads from a list of hosts, for Bazel's archives and toolchains.
5. Python, npm, Go.
