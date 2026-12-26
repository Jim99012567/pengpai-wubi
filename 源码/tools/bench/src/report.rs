//! 基准统计与输出辅助（T1.12）：确定性 RNG、P50/P99 分位、计时+分配计数、表格打印。

use std::hint::black_box;
use std::time::Instant;

/// xorshift64* 确定性伪随机（基准样本可复现）。
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    pub fn letter_ay(&mut self) -> u8 {
        b'a' + (self.below(25) as u8)
    }
}

/// 上取整分位（与 T1.3 `bench wubi` 口径一致）：`idx = ceil(p/100 * n)` 后取 `idx-1`。
pub fn percentile(sorted: &[u64], p: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = ((p / 100.0) * sorted.len() as f64).ceil() as usize;
    sorted[idx.saturating_sub(1).min(sorted.len() - 1)]
}

/// 一次测量结果（保留原始纳秒样本便于多类别合并）。
#[derive(Debug, Clone, Default)]
pub struct Measured {
    /// 单次操作延迟（ns）。
    pub ns: Vec<u64>,
    /// 分配计数窗口内的分配次数总和。
    pub allocs: u64,
    /// 分配计数窗口内覆盖的操作数（用于换算每次操作分配数）。
    pub alloc_ops: usize,
    /// 分配计数窗口内的分配字节总和。
    pub bytes: u64,
}

impl Measured {
    /// 合并另一组测量（用于跨类别总体统计）。
    pub fn merge(&mut self, other: &Measured) {
        self.ns.extend_from_slice(&other.ns);
        self.allocs += other.allocs;
        self.alloc_ops += other.alloc_ops;
        self.bytes += other.bytes;
    }

    /// 计算统计摘要。
    pub fn stats(&self) -> OpStats {
        let mut v = self.ns.clone();
        v.sort_unstable();
        let n = v.len();
        let allocs_per_op = if self.alloc_ops == 0 {
            0.0
        } else {
            self.allocs as f64 / self.alloc_ops as f64
        };
        let bytes_per_op = if self.alloc_ops == 0 {
            0.0
        } else {
            self.bytes as f64 / self.alloc_ops as f64
        };
        OpStats {
            n,
            p50_us: percentile(&v, 50.0) as f64 / 1000.0,
            p99_us: percentile(&v, 99.0) as f64 / 1000.0,
            max_us: v.last().copied().unwrap_or(0) as f64 / 1000.0,
            allocs_per_op,
            bytes_per_op,
        }
    }
}

/// 统计摘要。
#[derive(Debug, Clone, Default)]
pub struct OpStats {
    pub n: usize,
    pub p50_us: f64,
    pub p99_us: f64,
    pub max_us: f64,
    pub allocs_per_op: f64,
    pub bytes_per_op: f64,
}

/// 测量一批纯函数式样本：计时 `passes` 遍；随后单独跑一遍样本统计每次操作分配。
pub fn measure<T, R>(samples: &[T], passes: usize, mut f: impl FnMut(&T) -> R) -> Measured {
    let mut ns = Vec::with_capacity(samples.len() * passes);
    for _ in 0..passes {
        for s in samples {
            let t0 = Instant::now();
            let r = f(s);
            let dt = t0.elapsed().as_nanos() as u64;
            black_box(&r);
            drop(r);
            ns.push(dt);
        }
    }
    let mut allocs = 0u64;
    let mut bytes = 0u64;
    if !samples.is_empty() {
        crate::alloc::start();
        for s in samples {
            let r = f(s);
            black_box(&r);
        }
        let c = crate::alloc::stop();
        allocs = c.allocs;
        bytes = c.bytes;
    }
    Measured {
        ns,
        allocs,
        alloc_ops: samples.len(),
        bytes,
    }
}

/// 测量有状态操作序列（写入路径等）：逐次计时并在同一窗口内统计分配（I/O 主导，原子开销可忽略）。
pub fn measure_each<R>(count: usize, mut f: impl FnMut(usize) -> R) -> Measured {
    let mut ns = Vec::with_capacity(count);
    crate::alloc::start();
    for i in 0..count {
        let t0 = Instant::now();
        let r = f(i);
        let dt = t0.elapsed().as_nanos() as u64;
        black_box(&r);
        drop(r);
        ns.push(dt);
    }
    let c = crate::alloc::stop();
    Measured {
        ns,
        allocs: c.allocs,
        alloc_ops: count,
        bytes: c.bytes,
    }
}

/// 打印一张基准表。
pub fn print_table(heading: &str, rows: &[(&str, OpStats)]) {
    println!("== {heading}");
    println!(
        "{:<24} {:>7} {:>11} {:>11} {:>11} {:>10} {:>11}",
        "category", "n", "p50(us)", "p99(us)", "max(us)", "allocs/op", "bytes/op"
    );
    for (name, s) in rows {
        println!(
            "{:<24} {:>7} {:>11.2} {:>11.2} {:>11.2} {:>10.1} {:>11.0}",
            name, s.n, s.p50_us, s.p99_us, s.max_us, s.allocs_per_op, s.bytes_per_op
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentile_and_rng_deterministic() {
        assert_eq!(percentile(&[], 99.0), 0);
        assert_eq!(percentile(&[5], 50.0), 5);
        assert_eq!(percentile(&[1, 2, 3, 4, 5], 50.0), 3);
        assert_eq!(percentile(&[1, 2, 3, 4, 5], 99.0), 5);
        let mut a = Rng(42);
        let mut b = Rng(42);
        for _ in 0..10 {
            assert_eq!(a.next(), b.next());
        }
        let mut r = Rng(7);
        for _ in 0..100 {
            let c = r.letter_ay();
            assert!((b'a'..=b'y').contains(&c));
        }
    }

    #[test]
    fn measure_counts_allocations() {
        let samples: Vec<usize> = (0..16).collect();
        // 计数分配器是进程全局的，而 `cargo test` 默认并行跑同一测试二进制里的多个测试；
        // 其它测试线程在计数窗口内的分配会混入（偶发 allocs > 16，2026-12-19 实测 23）。
        // 断言仍要求一次**完全干净**的计数样本（恰 16 次/136 字节），只对窗口污染重试。
        let mut clean = None;
        for _ in 0..64 {
            let m = measure(&samples, 2, |n| vec![0u8; *n + 1]);
            assert_eq!(m.ns.len(), 32);
            assert_eq!(m.alloc_ops, 16);
            // 每次 vec![0u8; n+1] 恰 1 次分配；总字节 Σ(n+1) (n=0..=15) = 120 + 16 = 136
            if m.allocs == 16 && m.bytes == 136 {
                clean = Some(m);
                break;
            }
            assert!(m.allocs >= 16 && m.bytes >= 136, "自身分配不应丢失");
        }
        let m = clean.expect("64 次计数窗口都被其它测试线程干扰");
        let s = m.stats();
        assert_eq!(s.n, 32);
        assert_eq!(s.allocs_per_op, 1.0);
        assert!((s.bytes_per_op - 8.5).abs() < 1e-9);
    }
}
