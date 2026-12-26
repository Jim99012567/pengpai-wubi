//! L-06 手动性能基准：默认种子规模用户库 wubi_hits 分位数。
//! 运行：PP_BENCH_SEED_DIR="<含 defaults.ppjb/defaults.ppwb 的目录>" cargo test --release -p pp-dict --test wubi_hits_perf -- --ignored --nocapture
use pp_dict::{seed_default_store_if_missing, UserStore};
use std::fs;
use std::path::PathBuf;
use std::time::Instant;

#[test]
#[ignore = "manual perf baseline; requires PP_BENCH_SEED_DIR with defaults.ppjb/ppwb"]
fn wubi_hits_default_seed_prefix_percentiles() {
    let Some(seed) = std::env::var_os("PP_BENCH_SEED_DIR").map(PathBuf::from) else {
        eprintln!("skip: PP_BENCH_SEED_DIR not set");
        return;
    };
    let dir = std::env::temp_dir().join(format!("pp_wubi_hits_perf_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let copied = seed_default_store_if_missing(&dir, &seed);
    assert!(copied, "seed defaults missing in {seed:?}");
    let now = 1_800_000_000u64;
    let store = UserStore::open(&dir, now).unwrap();
    let n = store.entries().len();
    assert!(n >= 20_000, "expected default-scale entries, got {n}");
    let prefixes = [
        "a", "w", "n", "e", "i", "o", "u", "v", "b", "q", "wq", "wqiy",
    ];
    // 预热索引缓存
    let _ = store.wubi_hits("a", now, 100);
    for p in prefixes {
        let mut ds = Vec::new();
        let mut hit_count = 0usize;
        for _ in 0..200 {
            let t = Instant::now();
            let h = store.wubi_hits(p, now, 100);
            hit_count = h.len();
            ds.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        ds.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let at = |q: f64| ds[((ds.len() - 1) as f64 * q) as usize];
        println!("prefix={p:?} entries={n} hits={hit_count} p50={:.4}ms p95={:.4}ms p99={:.4}ms max={:.4}ms", at(0.50), at(0.95), at(0.99), at(1.0));
    }
    drop(store);
    let _ = fs::remove_dir_all(&dir);
}
