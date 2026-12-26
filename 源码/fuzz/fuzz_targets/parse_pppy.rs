#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    // 任意字节流：validate_pppy 必须返回 Ok/Err 而不 panic；Ok 时把各访问器与查询都跑一遍。
    pp_dict::fuzz_parse_pppy(data);
});
