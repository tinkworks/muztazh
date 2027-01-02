#!/usr/bin/env bash
# What could go wrong, on a small project: a build script with C, features, flags, a target, a git dependency that moves.
set -euo pipefail
R=/tmp/wrong; rm -rf $R; mkdir -p $R/app/src $R/dep/src; export CARGO_TARGET_DIR=$R/target CARGO_INCREMENTAL=0 CARGO_TERM_COLOR=never
cd $R/dep; git init -q; git config user.email a@b.c; git config user.name n
cat > Cargo.toml <<'T'
[package]
name="dep"
version="0.1.0"
edition="2021"
build="build.rs"
[features]
more=[]
T
cat > build.rs <<'T'
fn main(){ let o=std::env::var("OUT_DIR").unwrap();
 println!("cargo:rerun-if-changed=build.rs"); println!("cargo:rerun-if-env-changed=SAID");
 let f=format!("{}/stale",o); if std::env::var("SAID").as_deref()==Ok("first") { std::fs::write(&f,"x").unwrap(); }
 std::fs::write(format!("{}/g.rs",o),format!("pub const S:&str=\"{} {} {}\";",std::env::var("SAID").unwrap_or_default(),std::env::var("UNSAID").unwrap_or_default(),std::path::Path::new(&f).exists())).unwrap(); }
T
echo 'include!(concat!(env!("OUT_DIR"),"/g.rs")); pub fn f()->String{ format!("one {} {} {} {}",S,cfg!(feature="more"),cfg!(target_feature="avx2"),cfg!(debug_assertions)) }' > src/lib.rs
git add -A; git commit -qm one; A=$(git rev-parse HEAD); sed -i 's/"one/"two/' src/lib.rs; git commit -qam two; B=$(git rev-parse HEAD)
cd $R/app; echo 'fn main(){println!("{} {}",dep::f(), { let mut b=itoa::Buffer::new(); b.format(1).to_string() })}' > src/main.rs
toml() { printf '[package]\nname="app"\nversion="0.1.0"\nedition="2021"\n[dependencies]\nitoa="=1.0.11"\ndep={git="file://%s/dep",rev="%s"%s}\n%s\n[workspace]\n' $R "$1" "$2" "$3" > Cargo.toml; }
case_() { # name, then the change as a function
  rm -rf $R/target; toml $A "" ""; cargo generate-lockfile -q; env ${BASEENV:-X=1} cargo build -q --offline
  rm -rf $R/target/debug/{app,app.d,incremental,build/app,build/app-*,.fingerprint/app-*,deps/app-*}
  "$2"; cargo generate-lockfile -q; env ${ENV:-X=1} cargo build --offline ${ARGS:-} 2>&1 | grep Compiling | sed 's/^ */  near: /;s/(.*//' || true
  n=$($(find $R/target -maxdepth 3 -type f -name app -perm -u+x | head -1)); rm -rf $R/target
  env ${ENV:-X=1} cargo build -q --offline ${ARGS:-}; c=$($(find $R/target -maxdepth 3 -type f -name app -perm -u+x | head -1))
  if [ "$n" = "$c" ]; then echo "SAME  $1: $n"; else echo "WRONG $1: nearest '$n', nothing '$c'"; fi; unset ENV BASEENV ARGS; }
nothing() { :; }
c1() { toml $A "" ""; }; case_ "no change" c1
c2() { toml $B "" ""; }; case_ "git dependency moved, same version" c2
c3() { toml $A ',features=["more"]' ""; }; case_ "another feature" c3
c4() { toml $A "" $'[profile.dev]\ndebug-assertions=false'; }; case_ "profile" c4
ENV="RUSTFLAGS=-Ctarget-cpu=haswell" case_ "RUSTFLAGS" c1
ARGS="--target x86_64-unknown-linux-gnu" case_ "--target" c1
ENV="SAID=second" case_ "environment that the build script declares" c1
ENV="UNSAID=second" case_ "environment that it doesn't declare" c1
BASEENV="SAID=first" ENV="SAID=second" case_ "OUT_DIR keeps an old file when the script runs again" c1
