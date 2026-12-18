# bridge

A small C++ library that lets saku call libzypp through a C ABI.

`build.rs` builds it with CMake when the `zypp` feature is on, which is the default. It needs
`libzypp-devel`, `cmake`, `pkg-config` and `gcc-c++`. The functions are declared in
[`include/saku_zypp.h`](include/saku_zypp.h), and the Rust side is in
[`src/backend/zypp.rs`](../src/backend/zypp.rs).

## Rules

- No libzypp types in the header. Arguments are plain C types, results are JSON strings.
- One function per operation, not one per field.
- Exceptions must not cross the C boundary. Wrap the body in `guarded()`, which turns them into an
  error string.
- Returned strings are allocated with `malloc`; the caller frees them with `saku_string_free()`.
- libzypp is not thread-safe. Use a context from one thread only.

## Things to know

- The target and the package pool are loaded on first use, so `repos`, `addrepo` and `rmrepo` stay
  fast. Repository caches are loaded before the installed packages.
- `saku_build_cache()` is the one call that needs no context and takes no libzypp lock. `saku refresh`
  runs it in helper processes to build several caches at once.
- Files downloaded by the Rust side are only offered to libzypp, which still checks signatures and
  checksums. RPMs must go to the `.preload` directory: libzypp skips the signature check for packages
  it finds in its regular package cache.
- libzypp does not export every symbol its headers declare. `ChecksumAccess` in `saku_zypp.cpp` works
  around that for `CheckSum`.

## Missing

- A prompt for unknown signing keys. They are trusted and imported automatically.
- Showing package licenses for confirmation.
