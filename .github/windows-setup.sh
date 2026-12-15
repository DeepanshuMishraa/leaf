#!/bin/sh
# Prepares a Windows runner to build leaf with MSVC. Run it in bash after the
# Rust cache is restored and before `cargo build`.
#
# - mupdf's C wrapper uses initializers MSVC rejects, so cc builds it with
#   LLVM's clang-cl, and bindgen needs LLVM's libclang.
# - mupdf 0.8.0 names `max_align_t`, which MSVC's C headers don't define
#   (messense/mupdf-rs#284). This defines it as `f64`, MSVC's own C++
#   definition, in the fetched source. Cargo.lock stays the same, so the build
#   keeps `--locked`. Delete the patch once a mupdf release builds on MSVC.
set -eu

llvm='C:\Program Files\LLVM\bin'
printf '%s\n' "$llvm" >> "$GITHUB_PATH"
{
  printf 'LIBCLANG_PATH=%s\n' "$llvm"
  echo "CC=clang-cl"
} >> "$GITHUB_ENV"

cargo fetch --locked --target x86_64-pc-windows-msvc

cargo_home=$(cygpath -u "${CARGO_HOME:-$USERPROFILE/.cargo}")
found=0
for file in "$cargo_home"/registry/src/*/mupdf-0.8.0/src/device/native.rs; do
  [ -f "$file" ] || continue
  found=1
  grep -q 'type max_align_t' "$file" && continue
  printf '\n#[cfg(all(target_os = "windows", target_env = "msvc"))]\n#[allow(non_camel_case_types)]\ntype max_align_t = f64;\n' >> "$file"
  echo "Defined max_align_t in $file"
done
if [ "$found" = 0 ]; then
  echo "::warning::mupdf 0.8.0 isn't in Cargo.lock any more. If the new mupdf builds on MSVC, delete the max_align_t patch in .github/windows-setup.sh."
fi
