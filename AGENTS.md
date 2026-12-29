# muztazh

Fetches packages from public registries once, checks them, and serves them to every build.

## Rules

- Work on a branch and open a pull request. Never push to `main`.
- Never keep a package file, or send the end of one, that wasn't checked against what its registry publishes.
- An upstream that doesn't answer is a 502, never a 404: a client must not conclude that a package is gone. Only a 404
  that upstream itself gave is repeated, for a day at most.
- What Cloudflare's cache may keep is `public`, and only `packages` in the Worker says that, behind the check of the
  token. A client never sees it. A file that isn't checked to its end never is.
- The Worker never panics: that stops all requests of the instance. Numbers from outside are checked before they are
  used.
- Nothing a client sends picks the host that is asked. A name becomes a path only after a check of every byte.
- A format is done when its real client works against it in a test, with the second fetch from the cache.
- Never print a token, nor the line of a file that may hold one.
- A new dependency needs a reason: `default-features = false`, only the features used, one version
  of every crate (`deny.toml`).
- Rust only: no shell, Python or Groovy files. What a client reads only in its own language, like Gradle's init script,
  is written by `muztazh setup`. Where a script seems needed, build a tool in Rust. `scripts/` is the template's, and is
  to go the same way.
- No `unsafe`.
- Unit tests live in the module. `tests/` runs what is built: the binary, and the Worker in `workerd`. Tests write
  only under `CARGO_TARGET_TMPDIR`.
- A number in the README names the machine, the date and the command that reproduces it.

## Map

- `worker/`: muztazh as a Cloudflare Worker. `worker-build/` packs it: WebAssembly, and the JavaScript around it,
  which is generated and never committed.
  - `src/lib.rs`: the entry points: `answer` (the token) and `packages` (what is in R2), with Cloudflare's cache
    between them.
  - `src/one.rs`: the Durable Object that fetches a file or an index into R2, once for all who ask.
  - `src/cargo.rs`: crates: which paths there are, the sparse index, and the hashes in it.
  - `src/upstream.rs`: requests to registries.
  - `src/list.rs`: when the list of tokens is read again.
  - `src/cloudflare.rs`: R2, Durable Objects and settings, as Cloudflare's runtime has them.
  - `src/answer.rs`: what is in R2 as an HTTP answer.
- `tokens/`: tokens, in the three ways clients send them, and their last days.
- `src/`: the command line, and the server that Maven still has. It goes once the Worker serves Maven.
  - `src/auth.rs`: the file of tokens, and how it is changed. `src/setup.rs`: makes a client use muztazh.
  - `src/serve.rs`, `src/maven.rs`, `src/answer.rs`, `src/upstream.rs`, `src/rest.rs`: the server and its one format.
  - `src/store.rs`, `src/arrival.rs`, `src/flight.rs`: its files on disk, sent while they arrive, and one fetch for all.
- `tests/crates.rs`, `tests/tokens.rs`: the Worker in Cloudflare's runtime. `tests/maven.rs`: the server.
- `tests/support/`: a fake registry that counts what it is asked, an R2 that can fail, and a running muztazh.
- `docs/design.md`: the design, what is decided, and what is not built yet.

## Next

The order in `docs/design.md`.

## Validate

```bash
cargo fmt --check && cargo lint && cargo t
```

The Maven tests need Gradle 9 on the `PATH`, or its path in `$GRADLE`. The Worker's need
[workerd](https://github.com/cloudflare/workerd/releases), or its path in `$WORKERD`.

CI also runs `cargo deny`, repo-rules (`repo-rules.toml`), lock-rules, `cargo shear`, actionlint, zizmor,
shellcheck and typos. `ci` is the one check to require. `ci/tools.txt` and `ci/tools.sha256` pin repo-rules and
lock-rules, released binaries that `scripts/pinned-binary.sh` downloads and checks; they are copied from the
template, so a bump is made there and copied out, never here.

## Main is red

The run summary lists the merges it covers. Run the failed test alone at a commit in that range
until you find the one that broke it, then fix forward:

```bash
gh workflow run ci.yml -f job=rust -f ref=<full sha> -f test='test(=name)'
```
