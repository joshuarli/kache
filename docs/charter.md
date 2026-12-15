# Kache Charter

**Reuse the work. Never invent a hit.**

Kache makes repeated Rust and native compilation cheap enough for wide parallel work in the fleet. It should be one shared cache for compatible work across Forge, Cargo, and native builds, not a second compiler or a hidden source of build state.

- **A cache hit owes the same result as a fresh build.** Key on inputs that can affect the result: compiler and backend identity, flags and target, relevant environment, and dependency changes. Where identity is incomplete, miss or refuse. Never accept a fast hit because two paths happened to have the same name.
- **Own reuse, not code generation.** Let Forge own backend and LTO behavior and Buildlib own released inputs. Consolidate cacheable work only where the boundary is explicit; don't cache through dependencies you can't account for or collect artifacts a live build still needs.
- **Prove warmth where it pays.** Use real consumers at different scales, run clean and warm controls, and demonstrate invalidation and output agreement before reporting a speedup. Measure end-to-end overhead too; a store with high hit rates can still slow a build.

Kache serves the [Fleet Creed](https://github.com/laputa-systems/stuff/blob/main/docs/charter.md). See the [roadmap](roadmap.md) for the active consolidation work.
