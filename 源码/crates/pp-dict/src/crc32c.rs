//! CRC-32C（Castagnoli）实现：`ppwb`/`pppy`/用户日志的 payload 校验用（开发文档 §6.1）。
//!
//! 注意：workspace 白名单里的 `crc32fast` 是 **IEEE CRC-32**（多项式 0x04C11DB7），
//! 与 CRC-32C（多项式 0x1EDC6F41，反射 0x82F63B78）不是同一个算法，不能混用。
//! 本模块为标准校验值 `crc32c(b"123456789") == 0xE306_9283`。
//!
//! T4.4 冷首键优化：x86/x86_64 运行时检测 **SSE4.2**（`_mm_crc32_u64/u32/u8`）硬件指令，
//! 2.8 MB 拼音词典校验由逐字节 ~24 ms 降到 ~1 ms；无 SSE4.2 时回退 256 项查表实现（结果一致）。
//! 相比 slicing-by-8 查表（多 ~8 KB 常量），硬件路径几乎不增体积，x86 DLL 保持 <1.0 MB。

const POLY_REFLECTED: u32 = 0x82F6_3B78;

const fn make_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                (c >> 1) ^ POLY_REFLECTED
            } else {
                c >> 1
            };
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
}

static TABLE: [u32; 256] = make_table();

/// 计算 `data` 的 CRC-32C（初值 `!0`、输出取反）。
pub fn crc32c(data: &[u8]) -> u32 {
    crc32c_update(0, data)
}

/// 增量式 CRC-32C：`crc32c_update(0, a)` 后接 `crc32c_update(crc, b)` 等价于 `crc32c(a+b)`。
/// 注意这里的 `crc` 参数是「已取反的最终值」语义（首次传 0 即可）。
pub fn crc32c_update(crc: u32, data: &[u8]) -> u32 {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if std::arch::is_x86_feature_detected!("sse4.2") {
            // SAFETY: 已检测 SSE4.2；函数只读 `data` 并返回与查表实现一致的 CRC。
            return unsafe { crc32c_update_sse42(crc, data) };
        }
    }
    crc32c_update_table(crc, data)
}

/// 软件回退：逐字节查表（无 SSE4.2 的旧 CPU）。
fn crc32c_update_table(crc: u32, data: &[u8]) -> u32 {
    let mut c = !crc;
    for &b in data {
        let idx = ((c ^ u32::from(b)) & 0xFF) as usize;
        c = TABLE[idx] ^ (c >> 8);
    }
    !c
}

/// SSE4.2 硬件 CRC32C（x86：一次 4 字节；x86_64：一次 8 字节；尾部逐字节）。
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "sse4.2")]
unsafe fn crc32c_update_sse42(crc: u32, data: &[u8]) -> u32 {
    #[cfg(target_arch = "x86_64")]
    {
        use std::arch::x86_64::{_mm_crc32_u64, _mm_crc32_u8};
        let mut c = !crc;
        let (chunks, rem) = data.as_chunks::<8>();
        for ch in chunks {
            c = _mm_crc32_u64(u64::from(c), u64::from_le_bytes(*ch)) as u32;
        }
        for &b in rem {
            c = _mm_crc32_u8(c, b);
        }
        !c
    }
    #[cfg(target_arch = "x86")]
    {
        use std::arch::x86::{_mm_crc32_u32, _mm_crc32_u8};
        let mut c = !crc;
        let (chunks, rem) = data.as_chunks::<4>();
        for ch in chunks {
            c = _mm_crc32_u32(c, u32::from_le_bytes(*ch));
        }
        for &b in rem {
            c = _mm_crc32_u8(c, b);
        }
        !c
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_vectors() {
        // 标准 CRC-32C 校验向量
        assert_eq!(crc32c(b""), 0);
        assert_eq!(crc32c(b"123456789"), 0xE306_9283);
        assert_eq!(crc32c(b"\0\0\0\0"), 0x4867_4BC7);
        assert_eq!(crc32c(b"\xff\xff\xff\xff"), 0xFFFF_FFFF);
        assert_eq!(crc32c(b"hello"), 0x9A71_BB4C);
    }

    #[test]
    fn incremental_equals_oneshot() {
        let data: Vec<u8> = (0..=255u8).cycle().take(1000).collect();
        let whole = crc32c(&data);
        let mut c = 0u32;
        for chunk in data.chunks(7) {
            c = crc32c_update(c, chunk);
        }
        assert_eq!(c, whole);
        // 空块不改变结果
        assert_eq!(crc32c_update(whole, &[]), whole);
    }

    #[test]
    fn dispatch_matches_table_for_all_lengths_and_splits() {
        // 确定性伪随机字节流，覆盖 0..=40 的所有长度（含 8/4 字节块边界与尾部余数）。
        let mut buf = Vec::with_capacity(64);
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        for _ in 0..64 {
            x = x
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            buf.push((x >> 33) as u8);
        }
        let _ = TABLE[0];
        for len in 0..=40usize {
            let want = crc32c_update_table(0, &buf[..len]);
            assert_eq!(crc32c(&buf[..len]), want, "len={len}");
            for cut in 0..=len {
                let a = crc32c(&buf[..cut]);
                let b = crc32c_update(a, &buf[cut..len]);
                assert_eq!(b, want, "len={len} cut={cut}");
            }
        }
    }
}
