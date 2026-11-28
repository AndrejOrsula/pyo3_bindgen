<a id="browser-vm-build-provenance"></a>

# Browser VM build

`prepare-vm.py` builds the serial-only browser compiler guest. It verifies sources and
configuration against `assets.json`, caches missing archives from pinned URLs, and writes
`seabios-built.bin`, `bzImage`, `initramfs.cpio.gz`, and `vm-build.json` to an empty directory.

Run `prepare-vm.py` from this directory.

```sh
python3 prepare-vm.py --cache-dir /path/to/pinned-source-cache --output-dir /path/to/empty-output
```

`assets.json` pins URLs, sizes, and SHA-256 values for Linux 7.3.6 (kernel.org), BusyBox 1.36.1
(busybox.net), and SeaBIOS 1.17.0. SeaBIOS tag `rel-1.17.0` points to
`b52ca86e094d19b58e2304417787e96b940e39c6`. Configurations and guest `/init` are in
`provenance/`.

License notices in the source archives

| Source | Notice member | SHA-256 | Bytes |
|---|---|---|---:|
| Linux | `COPYING` | `fb5a425bd3b3cd6071a3a9aff9909a859e7c1158d54d32e07658398cd67eb6a0` | 496 |
| Linux | `LICENSES/preferred/GPL-2.0` | `8780e78a1a737e127f25a65f6d95269bffd36158dc261114de7859b490bfc5aa` | 18,600 |
| BusyBox | `LICENSE` | `bbfc9843646d483c334664f651c208b9839626891d8f17604db2146962f43548` | 18,348 |
| SeaBIOS | `COPYING` | `8ceb4b9ee5adedde47b31e975c1d90c73ad27b6b165a1dcd80c7c545eb65b903` | 35,147 |
| SeaBIOS | `COPYING.LESSER` | `a853c2ffec17057872340eee242ae4d96cbf2b520ae27d903e1b2fef1a5f9d1c` | 7,639 |

Distribute source archives and required notices with guest binaries. Linux and BusyBox use GPL-2.0.
SeaBIOS uses LGPL-3.0-or-later. Host tools stay outside the guest and output directory. The guest's
i386 Rust compiler, `wasm32-unknown-emscripten` library, and PyO3 `.rlib` use Rust 1.100.0.
Pyodide 314.0.8 builds the wheel with Rust 1.93.0.

Clean builds target Ubuntu 22.04 x86_64 with GCC 11+, GNU `ld` 2.38+, GNU Make 4.3+, Python 3,
and the kernel build utilities used by the script. It fetches and verifies task-local Zig 0.13.0,
Bison 3.8.2, Flex 2.6.4, GNU m4 1.4.18, ACPICA 20230628-1, and libsigsegv2 2.14-1ubuntu2.
`vm-build.json` records each tool's URL, version, archive size, and SHA-256. Debian copyright
metadata stays in the cache. The script installs no system packages.

Playground CI uses GitHub-hosted `ubuntu-24.04` x64. Host tools and the native i386 build require
x86_64. An ARM64 port needs an ARM64 Actions build. Host tools can change output bytes, so review
each `vm-build.json` and test results.

`provenance/zig-cc` invokes Zig 0.13.0 for `x86-linux-musl`, the last release whose Linux headers
provide `TCA_CBQ_MAX` and related `tc` types. The recipe builds Linux with `ARCH=i386`, builds
static i386 BusyBox, and installs its applets into initramfs. It verifies installed BusyBox is
byte-identical to the build output and a static ELF32 Intel 80386 executable. `/init` mounts
devtmpfs, proc, sysfs, executable tmpfs at `/tmp`, and the v86 9p share at `/mnt`. After the 9p
mount succeeds, it emits `BINDGEN_VM_READY` and starts the interactive BusyBox shell.

The SeaBIOS archive root is `seabios-1.17.0/`. Before building, the recipe sets `.version` to
`rel-1.17.0-0-gb52ca86` and `EXTRAVERSION=-pyo3-browser-v1`. The clean-build version generator
embeds neither build time nor host name; the script checks the version and rejects timestamps,
but does not scan host names. Use the release tarball because Gitiles changes archive-member
mtimes and prevents stable byte-pinned input.

Linux fixes UTC timestamp, user, host, version, `SOURCE_DATE_EPOCH`, and `KCONFIG_NOTIMESTAMP`.
Initramfs packaging fixes encoded-path order, UID/GID, mtimes, `newc`, and gzip level 9 with a zero
timestamp. Packaging is deterministic. Kernel and firmware bytes depend on the documented
compiler, binutils, and host versions. `vm-build.json` records host versions and output hashes.

Build commands preserve the caller's `PATH`, prepend task-local tools, and retain task-local
Zig cache paths. They discard inherited `MAKEFLAGS`, `MFLAGS`,
`MAKEOVERRIDES`, `GNUMAKEFLAGS`, `MAKEFILES`, `MAKELEVEL`, and `MAKE`; compiler
selection and flags (`CC`, `HOSTCC`, `CROSS_COMPILE`, `CFLAGS`, `KCFLAGS`,
`CFLAGS_KERNEL`, `HOSTLDFLAGS`, and related tool variables); all `KBUILD_*`,
`KCONFIG_*`, and `CONFIG_*` variables; compiler include/library search overrides;
tool selectors (`BISON`, `FLEX`, `YACC`, `PERL`, `PYTHON`); Python/Perl import overrides; and
archive-tool option variables. The script resets `LD_LIBRARY_PATH` to the pinned build-tool library
directory so Make and its children resolve the task-local `libsigsegv2` used by GNU m4. It leaves
`HOME` unchanged. Explicit command-line assignments select the BusyBox target compiler and the
Linux and BusyBox architectures.

Every Kbuild command sets `RUSTC=false`. Linux 7.3.6 probes host Rust for hidden Kconfig version
fields even for this C-only i386 guest. The override keeps the effective config independent of
host Rust.

The script runs these upstream builds: `make olddefconfig && make EXTRAVERSION=-pyo3-browser-v1 -jN`
for SeaBIOS, `make ARCH=i386 RUSTC=false olddefconfig && make -s ARCH=i386 RUSTC=false -jN bzImage` for Linux,
and `make ARCH=i386 oldconfig && make ARCH=i386 CC=provenance/zig-cc -jN` plus
`make ARCH=i386 CC=provenance/zig-cc CONFIG_PREFIX=<rootfs> install` for BusyBox.
The script caps `N` at 16 workers. The generated record lists effective config hashes, actual
byte sizes, and SHA-256 values. It uses relative output filenames and contains no scratch or
host-specific paths.
