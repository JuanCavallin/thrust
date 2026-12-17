# Merge verify prefetch (implemented: `crates/thrust/src/service/merge/prefetch.rs`)

Built as planned with a pipeline depth of one (the item right behind the one merging), the
work and the verify on a thread, a build slot taken without waiting, and cargo verifies skipped.
Measured: median merge 1.9 s -> 1.0 s with a 0.8 s verify (`tools/bench/merge-profile.sh`),
kit at low effort 45 s -> 40-41 s.

## Why

`tools/bench` kit (6 parallel tasks, then 1) at low effort: 45 s, of which ~7 s is the merge
queue landing six items one at a time after the last wave-1 worker ends (2.2 s each: 0.8 s
verify, ~1.4 s of the spec section 5 checks). The checks are at their floor
(`tools/bench/merge-profile.sh`: ~1.1 s per merge on Windows). The verifies are not: they run one
after another although each queued item's merged tree is known in advance when no conflict
occurs.

## Rejected: batched gate

One verify for several queued items, landing them together. It lands target states that were
never verified on their own, and a red batch must be bisected; it changes the guarantee of spec
section 5. Not without a spec change the person agrees to.

## Proposed: prefetch the per-item verifies

Spec section 5 stays exactly as it is: every item is validated, rebased onto the current target,
verified and landed alone, in order. What changes is only when its verify runs.

1. When the drain picks item 1 and items 2..k are queued behind it (same board and target,
   approval auto, clean worktrees: no leftovers to commit), build their prefix trees in scratch
   worktrees detached at T0: tree j = T0 + items 1..j rebased in order. A conflict ends the
   prefetch at j-1.
2. Run the verifies of trees 2..k in parallel with item 1's own gate (bounded by the runner's
   memory admission; never for a board whose verify builds with cargo unless each scratch gets
   its own CARGO_TARGET_DIR), and `remember` each result in `verify_cache` under its tree key.
3. The normal per-item path then finds its tree in the cache (`gate::lookup`) and skips straight
   to step 6. If anything differs (the target moved, a leftover commit, a person's edit), the
   tree differs, the cache misses, and the item verifies as today.

Correctness rests on the existing cache key (tree, argv, key files): a cached green is only ever
reused for the same tree. A red prefetch is not cached as red for a fix task (the per-item gate
reruns it), so attribution stays per item.

## Expected gain

Up to (k-1) x verify time per burst: ~4 s of kit's 45 s at 0.8 s verifies, more for slower
verifies (a cargo workspace), nothing for chains of single tasks.

## Risks

- Parallel verifies multiply CPU and memory use; cargo needs separate target dirs.
- Scratch worktrees add git work (~0.3 s each) that only pays when verify is slower than that.
- Crash mid-prefetch leaves scratch worktrees: they go in the existing scratch cleanup.

## Tests

- Prefetched green trees land without a second verify run (count verify calls).
- A target that moves after prefetch causes a cache miss and a normal verify.
- A conflict in item j prefetches 2..j-1 only.
- A red prefetch never creates a fix task by itself.
