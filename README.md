[![CI](https://github.com/joshuarli/kache/actions/workflows/ci.yml/badge.svg)](https://github.com/joshuarli/kache/actions/workflows/ci.yml)
[![Bench](https://github.com/joshuarli/kache/actions/workflows/bench.yml/badge.svg)](https://github.com/joshuarli/kache/actions/workflows/bench.yml)

# Kache

**Build once. Reuse the work.**

Kache is a compiler cache for Rust and C/C++ on Linux and macOS.
It restores matching compiler outputs across worktrees and CI runs, so you spend
less time rebuilding and less disk space storing the same bytes.

[Get started][first-reuse] · [Benchmarks][nav-benchmarks] · [Kache vs sccache][nav-comparison]

## Install

Each [release](https://github.com/joshuarli/kache/releases) is a `release-<sha>` prerelease of this repository, cut automatically
from each main commit whose `ci` and `lint` runs both passed. It ships `kache-<target>.tar.xz` and
`kache-engine-<target>.tar.xz` for `aarch64-apple-darwin`, and `kache-<target>-static.tar.xz` and
`kache-engine-<target>-static.tar.xz` for `aarch64-unknown-linux-musl` and `x86_64-unknown-linux-musl`,
plus `SHA256SUMS`. Each archive holds the binary, `LICENSE`, `THIRD-PARTY-NOTICES.txt` and an SPDX SBOM. The Linux archives publish first; the Darwin archives and the completed `SHA256SUMS`
follow on the same release when the macOS build finishes, so check that `SHA256SUMS` lists the archives
you need. Install both binaries from the same release
into `~/.cargo/bin` after checking both archives against `SHA256SUMS`, then run:

```bash
kache init
```

On machines managed by [joshuarli/usr](https://github.com/joshuarli/usr), `setup-kache` performs
those steps and records the installed binaries' digests in `~/.cargo/bin/.kache-release`.

Starting with 2.0.0-rc.3, Rust callers that exchange configuration values,
errors or serialization traits with Kache need the Laputa Deser 0.10.3 family
from Mycrates. Use the registry settings in `.cargo/config.toml` and the
workspace patches in `Cargo.toml` when integrating the crates. This source
release requires the alternate registry and cannot be published to crates.io.
Binary users can keep the installation procedure above.

To build from source, install both binaries from the repository root (Rust 1.95 or newer):

```bash
cargo install --path . --locked --bins
kache init
```

`kache init` shows the changes before applying them. It configures Cargo's compiler
wrapper and offers a background service. On Unix it also sets up C/C++ compiler
shims. Run `kache init --check` for a preview.

Then use Cargo as usual in your project. Kache caches eligible compiler work
automatically.

## See it reuse a build

Build the same revision in two worktrees with separate target directories.
The second can restore compatible outputs from the first.
[Try the walkthrough][first-reuse].

A new cache needs a build to fill it. Reuse requires matching inputs, toolchain,
and build settings. Unsupported compiler invocations run normally.
[What can be cached →](docs/index.mdx#current-support)

## Why use Kache?

- Reuse eligible Rust libraries, executables, and build scripts across worktrees.
  It also caches GCC and Clang.
- Keep identical output bytes once in a cache with a disk budget. On filesystems
  with copy-on-write cloning, restored outputs share disk blocks with the cache.
- Run builds together. Compiles with the same cache key share one in-flight
  build, while the scheduler paces compiler processes.
- Work fully offline. The cache lives on the local machine; nothing is uploaded.
- See what happened. Inspect hits and misses, then ask `kache explain` what changed.

Rust executables and build-script runs are cached by default.
See [platform support and caching limits](docs/index.mdx#current-support)
for workload details.

## Less disk per worktree

In a Firefox 151 benchmark with Kache 0.7.0 on macOS/APFS, the second worktree
added about 3 GB of new data.

Nightly workflows measure cold and warm builds of real projects, including
Firefox, LLVM, and SurrealDB. [Browse the benchmark reports][benchmark-guide]
to see the workload, platform, and validation behind each result.

## Watch a build and explain a miss

```bash
kache stats --full        # recorded hits, misses, and passthroughs
kache explain my_crate    # why a crate missed
kache doctor              # check your setup
```

Reports describe recorded builds. `Details missing` means those builds did
not record enough information to explain a miss. Enable detailed recording
before the next build with `kache config set cache.explain_miss true`;
this cannot reconstruct details from earlier builds.

## Add it to CI

Install both binaries from the same `release-<sha>` prerelease, run `kache init`,
then run your build. Persist the cache directory between CI runs if your CI
provider supports it.

## Star History

<a href="https://www.star-history.com/?repos=joshuarli%2Fkache&type=date&legend=top-left">
 <picture>
   <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/chart?repos=joshuarli/kache&type=date&theme=dark&legend=top-left" />
   <source media="(prefers-color-scheme: light)" srcset="https://api.star-history.com/chart?repos=joshuarli/kache&type=date&legend=top-left" />
   <img alt="Star History Chart" src="https://api.star-history.com/chart?repos=joshuarli/kache&type=date&legend=top-left" />
 </picture>
</a>


## Find your next step

| I want to… | Guide |
| --- | --- |
| Confirm my first cache hits | [Quick start][first-reuse] |
| Cache Make or CMake builds | [C/C++](docs/getting-started/c-cpp.mdx) |
| Change storage limits or build policy | [Configuration](docs/getting-started/configuration.mdx) |
| Investigate unexpected misses | [Troubleshooting](docs/getting-started/troubleshooting.mdx) |
| Understand cache keys and correctness | [How it works](docs/how-it-works/architecture.mdx) |
| Look up a command or flag | [Command reference](docs/commands/reference.mdx) |

## Help improve Kache

[Report a bug](https://github.com/joshuarli/kache/issues/new),
[request a feature](https://github.com/joshuarli/kache/issues/new),
or read [AGENTS.md](AGENTS.md) for the checks a pull request must pass.

Licensed under [Apache 2.0](LICENSE).


Run `kache --help` for the complete command reference and examples, including script-oriented and nested commands. Use `kache help <command>` for a focused page.

[first-reuse]: docs/getting-started/quick-start.mdx
[nav-benchmarks]: docs/benchmarks.mdx
[nav-comparison]: docs/getting-started/comparison.mdx
[benchmark-guide]: docs/benchmarks.mdx
