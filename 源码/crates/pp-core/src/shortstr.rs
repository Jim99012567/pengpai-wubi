//! 定长内联短 ASCII 串（T4.4 内存优化）。
//!
//! 五笔全码（1–4 位 a–y）与单字拼音音节（1–6 位 a–z）数量巨大（7 万+/1.7 万条），
//! 原先每条一个 `Box<str>` 堆分配：`CharEntry` 24 B + 堆块，`PinyinCharRow` 24 B + 堆块。
//! 改用内联定长表示后 `CharEntry`/`JianEntry`/`PinyinCharRow` 均降至 16 B 且零堆分配，
//! 每宿主进程少占约 2 MB 私有内存；接口通过 `Deref<Target = str>`/`AsRef<str>` 与 `&str` 互通。
//!
//! 非法输入不 panic：超过 `N` 字节的 ASCII 串截断到 `N` 字节（校验时长度不符仍会被拒绝），
//! 非 ASCII 串按空串存储（同样被校验拒绝）。

use std::fmt;
use std::ops::Deref;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct ShortStr<const N: usize> {
    len: u8,
    bytes: [u8; N],
}

impl<const N: usize> Default for ShortStr<N> {
    fn default() -> Self {
        Self {
            len: 0,
            bytes: [0u8; N],
        }
    }
}

impl<const N: usize> ShortStr<N> {
    pub fn new(s: &str) -> Self {
        let mut this = Self {
            len: 0,
            bytes: [0u8; N],
        };
        if s.is_ascii() {
            let n = s.len().min(N);
            this.bytes[..n].copy_from_slice(&s.as_bytes()[..n]);
            this.len = n as u8;
        }
        this
    }

    pub fn as_str(&self) -> &str {
        // SAFETY: 仅由 `new` 写入 ASCII 字节（或默认全 0），故始终是合法 UTF-8。
        unsafe { std::str::from_utf8_unchecked(&self.bytes[..self.len as usize]) }
    }
}

impl<const N: usize> Deref for ShortStr<N> {
    type Target = str;
    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl<const N: usize> AsRef<str> for ShortStr<N> {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl<const N: usize> fmt::Debug for ShortStr<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

impl<const N: usize> fmt::Display for ShortStr<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl<const N: usize> PartialOrd for ShortStr<N> {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl<const N: usize> Ord for ShortStr<N> {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.as_str().cmp(other.as_str())
    }
}

impl<const N: usize> From<&str> for ShortStr<N> {
    fn from(s: &str) -> Self {
        Self::new(s)
    }
}

impl<const N: usize> From<String> for ShortStr<N> {
    fn from(s: String) -> Self {
        Self::new(&s)
    }
}

impl<const N: usize> PartialEq<str> for ShortStr<N> {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl<const N: usize> PartialEq<&str> for ShortStr<N> {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl<const N: usize> PartialEq<ShortStr<N>> for str {
    fn eq(&self, other: &ShortStr<N>) -> bool {
        self == other.as_str()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_str_basics_and_overflow() {
        let s: ShortStr<5> = "wqiy".into();
        assert_eq!(&*s, "wqiy");
        assert_eq!(s.as_ref(), "wqiy");
        assert_eq!(s.len(), 4);
        assert!(s.starts_with("wq"));
        assert!(s < "wqiyv".into());
        let long: ShortStr<5> = "aaaaaa".into();
        assert_eq!(&*long, "aaaaa");
        let zh: ShortStr<5> = "工".into();
        assert_eq!(&*zh, "");
        assert_eq!(format!("{s:?}"), "\"wqiy\"");
        assert_eq!(size_of::<ShortStr<5>>(), 6);
        assert_eq!(size_of::<ShortStr<6>>(), 7);
    }
}
