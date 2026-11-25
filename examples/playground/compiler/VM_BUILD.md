# Browser VM build provenance

`prepare-vm.py` builds the serial-only guest assets used by the browser compiler.
It reads source and configuration pins from `assets.json`, verifies every input
by SHA-256 and size, and writes `seabios-built.bin`, `bzImage`,
`initramfs.cpio.gz`, and `vm-build.json` to an empty output directory.
Missing source and tool archives are fetched from their pinned URLs into the
cache.

From the directory containing this document and `prepare-vm.py`, run:

```sh
python3 prepare-vm.py --cache-dir /path/to/pinned-source-cache --output-dir /path/to/empty-output
```

The source archive URLs, sizes, and hashes are owned by `assets.json`. The VM
inputs are Linux 7.3.6 from kernel.org, BusyBox 1.36.1 from busybox.net, and
the official SeaBIOS 1.17.0 source release. Its `rel-1.17.0` tag resolves to
commit `b52ca86e094d19b58e2304417787e96b940e39c6`. The
matching Linux, BusyBox, and SeaBIOS configs and the guest `/init` script are local pins in
`provenance/`. BusyBox 1.36.1 remains the newest release that upstream labels stable; the
1.37.0 and 1.38.0 releases are labeled unstable, so the guest retains the
stable source and configuration.

The source archives retain these license notices:

| Source | Notice member | SHA-256 | Bytes |
|---|---|---|---:|
| Linux | `COPYING` | `fb5a425bd3b3cd6071a3a9aff9909a859e7c1158d54d32e07658398cd67eb6a0` | 496 |
| Linux | `LICENSES/preferred/GPL-2.0` | `8780e78a1a737e127f25a65f6d95269bffd36158dc261114de7859b490bfc5aa` | 18,600 |
| BusyBox | `LICENSE` | `bbfc9843646d483c334664f651c208b9839626891d8f17604db2146962f43548` | 18,348 |
| SeaBIOS | `COPYING` | `8ceb4b9ee5adedde47b31e975c1d90c73ad27b6b165a1dcd80c7c545eb65b903` | 35,147 |
| SeaBIOS | `COPYING.LESSER` | `a853c2ffec17057872340eee242ae4d96cbf2b520ae27d903e1b2fef1a5f9d1c` | 7,639 |

Linux and BusyBox are GPL-2.0; SeaBIOS is LGPL-3.0-or-later. Distribute the
source archives and notices alongside generated guest binaries as required by
their licenses. Build-only host tools are not copied to the guest or output
directory. The browser guest carries the i386 Rust 1.100.0 compiler and its
wasm32-unknown-emscripten standard library. They match the Rust 1.100.0 used to
build the prepacked PyO3 `.rlib`; Pyodide 314.0.8's separate wheel toolchain
remains Rust 1.93.0.

The clean-build baseline is Ubuntu 22.04 x86_64 with GCC 11 or newer,
GNU binutils `ld` 2.38 or newer, GNU Make 4.3 or newer, Python 3, and the
kernel build utilities listed by the script. The script fetches and verifies
task-local build tools: Zig 0.13.0, GNU Bison 3.8.2, Flex 2.6.4, GNU m4 1.4.18,
ACPICA 20230628-1, and libsigsegv2 2.14-1ubuntu2. Each exact URL, version,
archive size, and SHA-256 is recorded in `vm-build.json`; Debian package
copyright metadata remains in the cache. No system packages are installed.

Build outputs can vary across host versions. Record the exact inputs and test results for each qualifying build. The current amd64 host-tool pins and native i386 build recipe require
x86_64; ARM64 needs a toolchain port and a complete qualifying Actions build.

The BusyBox compiler wrapper `provenance/zig-cc` invokes Zig 0.13.0 for
`x86-linux-musl`. It is the last released Zig whose Linux headers provide
`TCA_CBQ_MAX` and the related types the enabled `tc` applet uses.
The recipe builds Linux with `ARCH=i386`, builds static
BusyBox with the same i386 target, then installs the applets into the initramfs.
It checks that the installed BusyBox is byte-identical to the build output and
is a static ELF32 Intel 80386 executable. The init script mounts devtmpfs,
proc, sysfs, an executable tmpfs at `/tmp`, and the v86 9p host share at `/mnt`;
it emits `BINDGEN_VM_READY` after the 9p mount succeeds and then starts the
interactive BusyBox shell.

The pinned SeaBIOS release archive has a `seabios-1.17.0/` root directory and
adds `.version` containing `1.17.0`. Its 279 tracked source files match the
pinned release commit by content; the archive sets group-write bits on tracked
files. The recipe unpacks that root directory and overwrites `.version` with
`rel-1.17.0-0-gb52ca86`, the version recorded by the tag, before building.
It also uses the fixed `EXTRAVERSION=-pyo3-browser-v1`. This uses SeaBIOS's
upstream version generator in its clean-build mode and avoids embedding a
wall-clock timestamp or build host name; the script requires the pinned version
string and rejects an embedded build timestamp, but does not separately scan for
host names. The release tarball is used because the Gitiles archive
endpoint rewrites member mtimes between requests and cannot serve as a stable
byte-pinned build input.

Linux build commands run with a fixed UTC build timestamp, user, host, version,
`SOURCE_DATE_EPOCH`, and `KCONFIG_NOTIMESTAMP`. The initramfs writer orders
entries by encoded path, fixes UID/GID and mtimes, writes `newc`, then applies
gzip level 9 with a zero timestamp. These controls make packaging deterministic
and make outputs reproducible on the documented, matching toolchain. They do
not promise identical kernel or firmware bytes across arbitrary compiler,
binutils, or host versions; `vm-build.json` records observed host versions and
the exact output hashes for each run.

Build subprocesses preserve the caller's `PATH`, then prepend the task-local
tool directory; they retain task-local Zig cache paths. They discard inherited
`MAKEFLAGS`, `MFLAGS`, `MAKEOVERRIDES`, `GNUMAKEFLAGS`, `MAKEFILES`, `MAKELEVEL`,
and `MAKE`, along with compiler selection and flags (`CC`, `HOSTCC`,
`CROSS_COMPILE`, `CFLAGS`, `KCFLAGS`, `CFLAGS_KERNEL`, `HOSTLDFLAGS`, and related
tool variables), all inherited `KBUILD_*`, `KCONFIG_*`, and `CONFIG_*` variables,
compiler include/library search overrides, tool selectors (`BISON`, `FLEX`,
`YACC`, `PERL`, `PYTHON`), Python/Perl import overrides, and archive-tool option
variables. The task-local `LD_LIBRARY_PATH` contains only the pinned build-tool
library directory. The environment cleanup removes any inherited loader path,
then restores this pinned directory before invoking build tools; Make and its
recipe children therefore resolve the pinned `libsigsegv2` used by task-local
GNU m4. `HOME` is left unchanged. Explicit command-line assignments
select the BusyBox target compiler and Linux/BusyBox architecture.

For the C-only i386 kernel, each Kbuild command sets `RUSTC=false`. Linux 7.3.6
probes an optional host Rust compiler for its hidden Kconfig version fields; this
upstream override keeps those fields and the effective config independent of the
caller's Rust installation. The guest config does not enable kernel Rust support.

The recipe's full upstream builds are `make olddefconfig && make EXTRAVERSION=-pyo3-browser-v1 -jN`
for SeaBIOS, `make ARCH=i386 RUSTC=false olddefconfig && make -s ARCH=i386 RUSTC=false -jN bzImage` for Linux,
and `make ARCH=i386 oldconfig && make ARCH=i386 CC=provenance/zig-cc -jN` plus
`make ARCH=i386 CC=provenance/zig-cc CONFIG_PREFIX=<rootfs> install` for BusyBox.
`N` is bounded by the script to 16 workers. The generated receipt contains the
effective config hashes and actual byte sizes and SHA-256 values; it uses
relative output filenames and contains no scratch paths or host-specific paths.
