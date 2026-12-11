# Incremental Update & Watch — Engineering Design

**Primary crates:** `rgctl-incremental`, `rgctl`  
**CLI:** `rgctl update`, `rgctl watch`, `rgctl serve --watch`

## 1. System Overview & Data Flow

Incremental update replaces the changed-file slice of an existing snapshot instead of rebuilding the repository.

```text
working tree / git diff
  -> BLAKE3 file hashes
  -> added/changed/deleted sets
  -> reverse-call cascade
  -> re-extract affected files
  -> delta compaction or streaming rebuild
  -> snapshot + file_hashes.json
```

## 2. Algorithm

1. Load `.rgctl/file_hashes.json` (version, indexed_at, last_commit, path→hash, path→node IDs).
2. Discover current files and compare BLAKE3 hashes.
3. Partition into added, changed, and deleted.
4. Expand changed files by reverse `Calls` hops (`cascade_depth`, default 1).
5. Re-extract affected files with the same language registry and extraction mode.
6. Merge the delta into the snapshot.
7. Choose delta compaction or streaming rebuild for large changes:
   - repo at least 500 files;
   - changed/extracted count above 5,000;
   - or changed fraction above 30%.
8. Persist updated snapshot and hash metadata.
9. `rgctl watch` uses a debounced filesystem watcher (default 25 ms from `[watch].debounce_ms`) and applies queued updates while holding a watch lock.

## 3. Inputs, Outputs & Artifacts

| Item | Contract |
|---|---|
| State | `.rgctl/file_hashes.json` |
| Snapshot | `.rgctl/graph.snapshot.bin` |
| Update result | added/changed/deleted files, nodes/edges added/removed, duration |
| Watch | debounced events, filtered by supported extensions, queued with a lock |

## 4. CLI Contract & Implementation Map

```bash
rgctl update
rgctl update --since HEAD~5
rgctl update --cascade-depth 2
rgctl watch
rgctl serve --watch
```

| Component | Source |
|---|---|
| Updater | `crates/rgctl-incremental/src/updater.rs` |
| File hashes | `crates/rgctl-incremental/src/file_tracker.rs` |
| Reverse cascade | `crates/rgctl-incremental/src/cascade.rs` |
| Watch loop | `src/cli/file_watch.rs` |
| Delta/compaction | `crates/rgctl-graph` `DeltaSegment`, `GraphCompactor` |

## 5. Limits & Boundaries

- Incremental correctness depends on complete file-hash metadata and accurate reverse call edges.
- A stale or partial hash state can produce confident wrong answers.
- Cascade depth 0 disables reverse-caller re-extraction.
- Watch is eventually consistent; edits during an update wait for the next queue turn.
- Generated files, unsupported languages, and deleted dependencies need explicit handling.

## 6. Validation

Tests cover file tracking, change detection, reverse cascade, large-delta thresholds, update results, and watcher debounce. Validate with `rgctl status` after an update and run a clean `discover` comparison on a disposable checkout when changing extraction semantics.

## Related

- [Analysis architecture](../analysis-architecture.md)
- [Graph storage](../graph-storage-architecture.md)
- [Snapshot diff](graph-diff-design.md)
