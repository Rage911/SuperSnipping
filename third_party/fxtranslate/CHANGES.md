# Changes made for SuperSnipping

This is fxtranslate 0.5.1 from crates.io with these changes:

- `src/gemmology_shim.cpp`: aligned memory is taken with `_aligned_malloc` when built with MSVC, which has no `std::aligned_alloc`.
- `build.rs`: the AVX2 flag for MSVC is `/arch:AVX2`.
- `Cargo.toml`: only the `rlib` is built; entries for tests and examples are removed together with the files.
- `build.rs`: `NDEBUG` is defined, so that asserts do not put local file paths into the program.
- `src/spm.rs`: `decode` turns byte pieces (`<0xNN>`) into the characters they stand for instead of printing their names.
