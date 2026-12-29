# muztazh

Fetches packages from public registries once, checks them, and serves them to every build.

A prototype. It serves Rust crates; Maven, Bazel's downloads, Python, npm and Go are planned, in that order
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

## With Bazel

`bazel fetch --downloader_config=muztazh.cfg` sends crate downloads here, with this file:

```
rewrite static.crates.io/crates/([^/]+)/([^/]+)/download http://127.0.0.1:8080/cargo/crates/$1/$1-$2.crate
rewrite static.crates.io/crates/([^/]+)/([^/]+\.crate) http://127.0.0.1:8080/cargo/crates/$1/$2
```

## With tokens

An address other people can reach needs `--tokens FILE`, or it won't start. The file has a line for each client: a name,
a space, and the SHA-256 of its token, as `printf %s "$TOKEN" | shasum -a 256 | cut -d " " -f 1` writes it.

`--url` is the address clients use, when it isn't the one after `--listen`. cargo is told to fetch crate files, and to
send its token, there. With `--listen 0.0.0.0:…` it is needed.

cargo sends its token from `CARGO_REGISTRIES_MUZTAZH_TOKEN` or `cargo login --registry muztazh`.

## What it promises

- A file whose SHA-256 isn't the index's is never sent or kept, nor is one that was cut off: the answer is a 502.
- Requests for the same file at the same time are one request upstream.
- While upstream is down, what is here is still served: a crate file always, an index for at most 7 days after its last check (`--stale-limit`).
- A crate file that is here is served even after its registry has removed it.

## Limits

- Nothing is ever deleted: the directory grows.
- A file is fetched whole before its first byte is sent.
- TLS is left to what is in front of it.

## License

[FSL-1.1-ALv2](LICENSE-FSL.md).
