# rs_moka

Caches with the API of the Rust crate `moka` 0.12, for programs made by `shibac import`.
`sync::Cache` is for threads, and `future::Cache` for tasks of [`rs_tokio`](../rs_tokio/README.md).

```shiba
use rs_moka::sync::Cache
use std::time::Duration

fn main() {
    let cache: Cache<String, u32> = Cache::builder().max_capacity(1000).time_to_live(
        Duration::from_secs(60),
    ).build()
    // Of many threads that ask at once, one makes the value.
    let length = cache.get_with("kiwi".to_string(), fn() { 4 })
    assert_eq(length, 4)
    assert_eq(cache.get("kiwi"), Some(4))
}
```

The program needs `panic = "unwind"` in its profile, which `shibac import` writes.

Which entry goes is decided as in moka: by TinyLFU, or `EvictionPolicy::lru()`, when the cache
is full, and by `time_to_live` and `time_to_idle`. A weigher and an eviction listener work as
there. As there too, `entry_count` and evictions lag: they catch up with a later call, or with
`run_pending_tasks`.

An eviction listener is called for one key in the order of the changes, and never twice at once
for the same key. It should not wait for another call that changes that key.

## Differences from Rust

- What is a future in Rust is a closure here, and the call waits:
  `cache.get_with(key, fn() { load(key) })`. The listener of `async_eviction_listener` returns
  the work as a `Box<dyn FnOnce() + Send>`, which `.boxed()` of `future::FutureExt` makes.
- One lock guards the whole cache, so many threads at once are slower than in moka. The `Eq` of a key
  must not use the cache.
- Each call that has news for an async listener starts a task for it, so it goes on when the
  caller is stopped. That costs a fifth of a millisecond, and nothing with a sync listener.
- There is no `expire_after`, `invalidate_entries_if`, `build_with_hasher`, `segments` or
  `SegmentedCache`.
- `weighted_size` is exact. That of moka 0.12.16 drifts when an entry is updated and removed
  before the pending tasks run.
- `Iter` gives the entries of when it was made; one inserted later may be left out.
