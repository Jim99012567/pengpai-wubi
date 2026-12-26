# cargo-fuzz 目标（pp-dict）

- `parse_ppwb`：入口 `pp_dict::fuzz_parse_ppwb(data)` —— 任意输入不得 panic；`validate_ppwb` 通过时
  顺带触达 `meta / entry / entry_text / exact_range / prefix_range / topk_row_indices` 等全部访问器。
- `parse_pppy`：入口 `pp_dict::fuzz_parse_pppy(data)` —— 任意输入不得 panic；`validate_pppy` 通过时
  顺带触达 `meta / key_record / key_bytes / entry / entry_text / find_key / exact_hits / prefix_keys / prefix_hits` 等全部访问器与查询。
- 标准运行方式（需 nightly 工具链 + `cargo-fuzz`）：

  ```bash
  cargo install cargo-fuzz
  cargo +nightly fuzz run parse_ppwb
  cargo +nightly fuzz run parse_pppy
  ```

  libFuzzer 运行需要 nightly 与 `cargo-fuzz`；如果环境未安装，可使用等价验证的集成测试（与 cargo-fuzz 目标共用同一入口函数）：
  - `crates/pp-dict/tests/ppwb_format.rs`：`fuzz_corpus_seeds_pass`、`fuzz_mutation_harness_light`（常规）/ `fuzz_mutation_harness_heavy`（`--ignored`，release 下跑）。
  - `crates/pp-dict/tests/pppy_format.rs`：同名三组测试（`fuzz_parse_pppy` 入口）。
- 种子语料由构建器确定性生成，可复现：

  ```bash
  cargo test -p pp-dict --test ppwb_format -- --ignored regenerate_fuzz_corpus
  cargo test -p pp-dict --test pppy_format -- --ignored regenerate_fuzz_corpus
  ```

  生成 `corpus/parse_ppwb/seed_{empty,mini}.ppwb`（0 词条 / 10 词条）与
  `corpus/parse_pppy/seed_{empty,mini}.pppy`（0 词条 / 14 词条，含同键不同 kind、同权码序、非 BMP）。
