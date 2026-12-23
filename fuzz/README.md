# Fuzzing PDFty

Each target in `fuzz_targets/` states what it checks in its first lines. Run these from the repository root, with a nightly toolchain and `cargo install cargo-fuzz`.

## Run a target

```bash
mkdir -p fuzz/corpus/font
cp fuzz/seeds/font/* fuzz/corpus/font/
cargo fuzz run font -- -max_total_time=120 -rss_limit_mb=2048 -timeout=10
```

Keep the output of a long run in `fuzz/logs/`, which git ignores.

## Reproduce a crash

```bash
cargo fuzz run font fuzz/artifacts/font/crash-<hash>
cargo fuzz tmin font fuzz/artifacts/font/crash-<hash>
```

The second command shrinks the input. Once the crash is fixed, copy the input to `fuzz/seeds/<target>/crash-<what it was>`. Leave out an input that still takes seconds to run: it slows every run that starts from the seeds.

## Add a seed

- **`open`, `rewrite`, `edit`, `ops`:** the input is the file or the content stream itself, so copy it into `fuzz/seeds/<target>/`.
- **`image`:** ten choice bytes, then the image's encoded data.
- **`filters`:** one choice byte, then the encoded data, then as many bytes of parameters.
- **`draw`, `rasterize`, `font`:** ten choice bytes, then the page's parts in equal shares. Add the seed to `built_seeds` in `src/seeds.rs`, then write it from `fuzz/`:

```bash
cargo run --example write_seeds
```
