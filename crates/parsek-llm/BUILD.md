# Building `parsek-llm` (llama.cpp) for development and release

`parsek-llm` links llama.cpp statically through `llama-cpp-2` / `llama-cpp-sys-2`
**0.1.161**. The sys crate's `build.rs` runs CMake on the vendored llama.cpp
sources and bindgen on its headers. Everything below was derived from that
`build.rs` and from `llama.cpp/ggml/CMakeLists.txt` and
`ggml/src/ggml-cpu/CMakeLists.txt` of this exact version; re-check it when
bumping the crate.

## Toolchain requirements

| OS      | Needed at build time |
|---------|----------------------|
| all     | CMake ≥ 3.14 on `PATH`, a C/C++17 compiler, libclang (bindgen) |
| macOS   | Xcode command-line tools (Apple clang, Metal SDK, libclang included) |
| Linux   | `gcc`/`g++` or clang, `cmake`, `libclang-dev` (Debian/Ubuntu: `apt install cmake clang libclang-dev`) |
| Windows | Visual Studio Build Tools (MSVC + Windows SDK), CMake, LLVM (for `libclang.dll`; set `LIBCLANG_PATH` if it is not found) |

Verified with CMake 4.5.1 (Homebrew): no `CMAKE_POLICY_VERSION_MINIMUM`
workaround is needed for llama.cpp 0.1.161's CMake files.

No network access is needed: llama.cpp is vendored in the sys crate and
`LLAMA_CURL` is forced off.

## Cargo features

`parsek-llm` disables `llama-cpp-2`'s default features and enables only
`common` (needed for the exception-safe grammar wrappers). Consequences:

* **No OpenMP.** ggml uses its own thread pool. There is no `libgomp`
  (Linux/MinGW) or `vcomp140.dll` (MSVC) runtime dependency, and no OpenMP
  toolchain is needed. (`llama-cpp-2`'s default would add `-lgomp` on `*-gnu`
  targets.)
* **Metal** is enabled automatically by `llama-cpp-2` on `aarch64-apple-darwin`
  (and CMake's default turns `GGML_METAL` on for every Apple target). The Metal
  shader library is embedded in the binary (`GGML_METAL_EMBED_LIBRARY`), so no
  `.metallib` has to be shipped. On Intel Macs `Gpu::Auto` deliberately runs on
  the CPU.
* `GGML_BLAS` is forced off on Apple by the sys crate; Accelerate is still
  linked (used by ggml's CPU code).

Opt-in features of `parsek-llm` (forwarded to `llama-cpp-2`):

| Feature         | Effect | Extra requirement |
|-----------------|--------|-------------------|
| `vulkan`        | `GGML_VULKAN=ON`, links `vulkan-1` / `libvulkan` | Vulkan SDK (`VULKAN_SDK` env var is **mandatory** on Windows), `glslc` |
| `cuda`          | `GGML_CUDA=ON`; static cudart/cuBLAS on Linux, DLLs on Windows | CUDA toolkit, `nvcc`; the CUDA DLLs (Windows) or driver (`libcuda`) at run time |
| `rocm`          | `GGML_HIP=ON`, links `amdhip64`, `rocblas`, `hipblas` dynamically | ROCm (`ROCM_PATH`/`HIP_PATH`) |
| `static-stdcxx` | Linux: link `libstdc++` statically (`-l static=stdc++`) | `libstdc++.a` from the compiler |

Default features build on a stock GitHub runner of every OS with only CMake, a
C/C++ toolchain and libclang.

## Debug vs. release compilation of llama.cpp

The sys crate does **not** derive the CMake build type from Cargo's
`opt-level`: it passes `CMAKE_BUILD_TYPE=Release`, or `RelWithDebInfo` when
Cargo's `DEBUG` is true for the package (override: `LLAMA_LIB_PROFILE`). The
workspace sets `[profile.dev.package."*"] opt-level = 3, debug = false`, so
`cargo build` / `cargo test` compile llama.cpp with `-DCMAKE_BUILD_TYPE=Release`
(observed in the CMake invocation). Even with debug info it would be
`RelWithDebInfo` (`-O2`), never an unoptimised Debug build. On MSVC the sys crate
re-injects `/O2 /Ob2 /DNDEBUG` to work around `cmake-rs` dropping them.

## CPU instruction sets (the part that decides `SIGILL` vs. speed)

### What the default gives

`build.rs` always sets `GGML_NATIVE=OFF` unless `RUSTFLAGS` contains
`-C target-cpu=native`. It then maps Rust `target_feature`s to ggml options —
but only to turn them **on** (`avx`→`GGML_AVX`, `avx2`→`GGML_AVX2`, `fma`,
`f16c`, `bmi2`, `sse4.2`→`GGML_SSE42`, `avx512vnni`/`vbmi`/`bf16`, `avxvnni`).
It never turns anything off. What remains is decided by ggml's CMake defaults:

* `GGML_SSE42`, `GGML_AVX`, `GGML_AVX2`, `GGML_BMI2`, `GGML_FMA`, `GGML_F16C`
  default to **ON** when `GGML_NATIVE` is off and the build is *not* a
  cross-compilation and `SOURCE_DATE_EPOCH` is unset (`INS_ENB` in
  `ggml/CMakeLists.txt`); AVX-512, AVX-VNNI and AMX default to off.
* They default to **OFF** (plain x86-64/SSE2 kernels, several times slower) when
  CMake considers the build a cross-compilation or `SOURCE_DATE_EPOCH` is set
  (common in reproducible-build pipelines).

So a plain `cargo build --release` on an x86-64 CI runner produces a binary
whose llama.cpp requires **AVX2 + FMA + F16C + BMI2 (x86-64-v3 class:
Intel Haswell 2013+, AMD Zen/Excavator)**, while the Rust code itself targets
baseline x86-64. On MSVC the same options select `/arch:AVX2`.

`parsek-llm` checks at backend initialisation whether the processor has every
extension ggml was compiled for (`ggml_cpu_has_*` vs.
`is_x86_feature_detected!`) and returns `Error::Backend("this build requires a
processor with AVX2, …")` instead of crashing with `SIGILL`. (A C++ static
initialiser compiled with AVX could in theory still fault before `main`; none is
known in this llama.cpp version.)

There is no `native` cargo feature; `-C target-cpu=native` is the only way to
get `GGML_NATIVE=ON` and must never be used for distributed artifacts.

### Runtime CPU dispatch

`GGML_CPU_ALL_VARIANTS` (one CPU backend per instruction-set level, chosen at
load time) is available only through the `dynamic-backends` feature of
`llama-cpp-2`, which implies `dynamic-link`: llama.cpp is built as shared
libraries and the CPU variants as loadable modules (`GGML_BACKEND_DL`) that must
be shipped next to the executable and loaded with
`ggml_backend_load_all_from_path`. It is **not** possible with static linking,
and `parsek-llm` does not expose it.

### Release recipes

**(a) Portable x86-64 Linux/Windows with AVX2-class performance**

Pin the level explicitly so it does not depend on whether CMake thinks it is
cross-compiling:

```sh
# Rust and llama.cpp both target x86-64-v3 (Haswell/Zen and newer).
RUSTFLAGS="-C target-cpu=x86-64-v3"
# build.rs then passes -march=x86-64-v3 to CMake and turns on
# GGML_AVX/AVX2/FMA/F16C/BMI2/SSE42. Make the remaining ones explicit:
GGML_AVX512=OFF GGML_AVX_VNNI=OFF GGML_AVX512_VNNI=OFF GGML_AVX512_VBMI=OFF GGML_AVX512_BF16=OFF
```

Alternatively keep Rust at baseline and set only the ggml options
(`GGML_SSE42=ON GGML_AVX=ON GGML_AVX2=ON GGML_FMA=ON GGML_F16C=ON GGML_BMI2=ON
GGML_AVX512=OFF`); `GGML_*` environment variables are forwarded to CMake by
`build.rs` (options it sets itself win). Either way the minimum CPU is
x86-64-v3; on older CPUs the app reports the error above.

For machines without AVX2 (pre-2013 CPUs, Pentium/Celeron/Atom up to ~2021) an
optional second "compatibility" artifact can be built with
`RUSTFLAGS="-C target-cpu=x86-64-v2"` and
`GGML_AVX=OFF GGML_AVX2=OFF GGML_FMA=OFF GGML_F16C=OFF GGML_BMI2=OFF GGML_SSE42=ON`.

**(b) aarch64**

* **macOS (Apple Silicon):** nothing to set. No `-march` is passed, so Apple
  clang's default for `arm64-apple-macosx` (the `apple-m1` CPU: NEON, dotprod,
  fp16; no i8mm) is used, which every Apple Silicon Mac supports. **Set
  `MACOSX_DEPLOYMENT_TARGET`** to the app's minimum macOS (e.g. `13.0`): without
  it the `cc` crate passes `-mmacosx-version-min=<build host's macOS>` to CMake
  and the binary refuses to start on older macOS releases.
* **Linux:** `build.rs` forces `GGML_CPU_ARM_ARCH=armv8-a` (overriding any
  environment value) unless `-C target-cpu=native`. That baseline runs on every
  64-bit ARM CPU but lacks the dotprod/i8mm int8 kernels, so quantized models run
  noticeably slower than on a native build. It cannot be raised without
  `target-cpu=native` (non-portable) or `dynamic-backends` (see above);
  `-C target-cpu=<cpu name>` does not help because `build.rs` forwards it as
  `-march=<cpu name>`, which GCC/clang reject for ARM CPU names.

## Platform link details

**Linux.** llama.cpp is C++: `libstdc++.so.6` is linked dynamically by default
(`static-stdcxx` feature links it statically; `libgcc_s` stays dynamic). With
OpenMP disabled there is no `libgomp.so.1` dependency. Vulkan/ROCm builds
depend on the respective shared libraries at run time. The glibc baseline is
that of the build image; build on the oldest distribution you support (or a
manylinux-style image).

**Windows (MSVC).** llama.cpp is built with the **dynamic** CRT (`/MD`) by
default; its CRT must match Rust's choice:
* default Rust (`/MD`): ship or require the Visual C++ 2015–2022
  redistributable (`vcruntime140.dll`, `msvcp140.dll`);
* `RUSTFLAGS="-C target-feature=+crt-static"`: set `LLAMA_STATIC_CRT=1` and
  `CMAKE_MSVC_RUNTIME_LIBRARY=MultiThreaded` as well, otherwise the link mixes
  `/MT` and `/MD` objects (LNK2038 and unresolved `__imp_` symbols). The first
  variable alone is not enough: with CMake policy CMP0091, CMake takes the
  runtime from the second and ignores the `/MT` flag the first one adds.
`advapi32` is linked by the sys crate. The `windows-gnu` targets work too but
are not the tested path.

**macOS.** Links the `Foundation`, `Metal`, `MetalKit` and `Accelerate`
frameworks and `libc++`, all part of the OS.

## Other runtime defaults chosen by `parsek-llm`

* Weights are memory-mapped (`mmap`), never `mlock`ed: fast loads, pages shared
  with the OS file cache, no failure on systems with low `RLIMIT_MEMLOCK`.
* Flash attention is left on llama.cpp's `auto` policy (enabled when the backend
  supports it for the model); the KV cache stays with the offloaded layers
  (`offload_kqv`), and host ops may be offloaded (`op_offload`), both
  llama.cpp defaults.
* `swa_full = true`: sliding-window models (Gemma 3) keep a full-size cache so
  that the common-prefix reuse between documents stays valid. This costs KV
  memory proportional to the context for those models.
* Context default 8192 tokens (clamped to the model's trained context), logical
  batch `min(2048, context)`, physical batch `min(512, batch)`.

## Process exit

ggml's Metal backend asserts at exit-time cleanup that every GPU buffer was
freed and aborts otherwise. The application must drop every `Model` (join the
inference worker) before `main` returns or `std::process::exit` is called.

