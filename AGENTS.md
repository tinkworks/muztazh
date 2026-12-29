# muztazh

Fetches packages from public registries once, checks them, and serves them to every build.

## Rules

- Work on a branch and open a pull request. Never push to `main`.
- Never keep a package file, or send the end of one, that wasn't checked against what its registry publishes.
- An upstream that doesn't answer is a 502, never a 404: a client must not conclude that a package is gone. Only a 404
  that upstream itself gave is repeated, for a day at most.
- What Cloudflare may keep for everyone is `public`, and only the Worker gets that. A file that isn't checked to its end
  never is.
- Nothing a client sends picks the host that is asked. A name becomes a path only after a check of every byte.
- A format is done when its real client works against it in a test, with the second fetch from the cache.
- Never print a token, nor the line of a file that may hold one.
- A new dependency needs a reason: `default-features = false`, only the features used, one version
  of every crate (`deny.toml`).
- Rust only: no shell, Python or Groovy files. What a client reads only in its own language, like Gradle's init script,
  is written by `muztazh setup`. Where a script seems needed, build a tool in Rust. `scripts/` is the template's, and is
  to go the same way.
- No `unsafe`.
- Unit tests live in the module. `tests/cli.rs` and a file for each format run the built binary. Tests write only under
  `CARGO_TARGET_TMPDIR`.
- A number in the README names the machine, the date and the command that reproduces it.

## Map

- `src/main.rs`: the command line.
- `src/serve.rs`: the listener, who may ask, the log, and which format a path belongs to.
- `src/cargo.rs`: crates: the sparse index and the crate files.
- `src/maven.rs`: Maven repositories: lists of versions, files and their checksums, and what isn't there.
- `src/rest.rs`: how long an upstream is waited for, and left alone after a failure.
- `src/store.rs`: files on disk. A blob has its name only when it is whole, hashed and synced.
- `src/arrival.rs`: a file sent while it arrives, its last piece only when it was checked.
- `src/flight.rs`: one fetch for all who ask at the same time.
- `src/upstream.rs`: requests to registries.
- `src/answer.rs`: a file as an HTTP answer: ranges, conditions, how long it may be kept.
- `src/auth.rs`: the file of tokens, and how it is changed.
- `tokens/`: tokens, in the three ways clients send them, and their last days. The server and the Worker share it.
- `edge/`: the Cloudflare Worker that checks tokens before the cache is asked. `edge-build/` packs it: WebAssembly, and
  the JavaScript around it, which is generated and never committed.
- `src/setup.rs`: `muztazh setup`: makes a client use muztazh. The tests set their clients up with it.
- `tests/edge.rs`: the Worker in Cloudflare's runtime, in front of a running muztazh.
- `tests/support/`: a fake registry that counts what it is asked, and a running muztazh.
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
