#!/bin/sh
# SPDX-License-Identifier: BSD-2-Clause
set -eu
sdk=/build/sysroots/devuan-excalibur/amd64
test -r "$sdk/usr/include/stdio.h"
target=x86_64-unknown-linux-gnu
flags="--target=x86_64-linux-gnu --sysroot=$sdk --gcc-install-dir=$sdk/usr/lib/gcc/x86_64-linux-gnu/14"
export CC=clang CXX=clang++ CFLAGS="$flags" CXXFLAGS="$flags -stdlib=libstdc++" LDFLAGS="-fuse-ld=lld"
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=clang
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS="-Clink-arg=--target=x86_64-linux-gnu -Clink-arg=--sysroot=$sdk -Clink-arg=--gcc-install-dir=$sdk/usr/lib/gcc/x86_64-linux-gnu/14 -Clink-arg=-fuse-ld=lld"
set -- -DCMAKE_SYSTEM_NAME=Linux -DCMAKE_SYSTEM_PROCESSOR=x86_64 -DCMAKE_SYSROOT="$sdk"
channel=$(python3 -c 'import tomllib; print(tomllib.load(open("rust-toolchain.toml","rb"))["toolchain"]["channel"])')
export RUSTUP_AUTO_INSTALL=0
if ! rustup run "$channel" rustc --version >/dev/null 2>&1 && rustup run stable rustc --version | grep -Fq "rustc $channel "; then channel=stable; fi
rustup run "$channel" rustc --version || { echo "Provision Rust $channel and $target as administrator"; exit 1; }
rustup run "$channel" cargo build --frozen --release -p neo-j2k --lib --target "$target"
rlib="target/$target/release/libneo_j2k.rlib"
test -s "$rlib"
rustup run "$channel" cargo package -p neo-j2k --locked --offline
cat > smoke.rs <<'RS'
fn main() {
    let mut dec = neo_j2k::Decoder::new(neo_j2k::DecoderConfig::default());
    assert!(dec.read_header(&[]).is_err());
    let mut dec = neo_j2k::Decoder::new(neo_j2k::DecoderConfig::default());
    let data = include_bytes!("corpus/generated/size_1x1_rgb.j2k");
    let image = dec.decode(data, neo_j2k::DecodeParams::default()).expect("RGB decode");
    assert!(!image.truncated);
    assert_eq!(image.components.len(), 3);
    assert!(image.components.iter().all(|plane| plane.samples().len() == 1));
    println!("smoke: PASS");
}
RS
rustup run "$channel" rustc --edition=2024 --target "$target" --extern "neo_j2k=$rlib" -Clinker=clang $CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS smoke.rs -o smoke
set -- smoke
python3 - "$@" <<'ENDPY'
import re, subprocess,sys
for p in sys.argv[1:]:
    def llvm(*args):return subprocess.check_output(args+ (p,),text=True)
    if p.endswith(('.dll','.exe')):
        if 'IMAGE_FILE_MACHINE_AMD64' not in llvm('llvm-readobj','--file-headers'):sys.exit('Wrong PE machine: '+p)
        print('PASS: AMD64 PE',p)
        continue
    text=llvm('llvm-readelf','-h','-d','-V')
    if not re.search(r'Machine:.*(?:X86-64|x86-64|AMD64)',text) or 'ELF64' not in text:sys.exit('Wrong ELF: '+p)
    if re.search(r'\((RPATH|RUNPATH)\)|GLIBC_PRIVATE|libc\.so\.7\b',text):sys.exit('Unexpected ABI or embedded path: '+p)
    need=text.split('Version needs section')[-1]
    versions={}
    for k,cap in [('GLIBC',(2,41)),('GLIBCXX',(3,4,33)),('CXXABI',(1,3,15))]:
        v=max((tuple(map(int,m.split('.'))) for m in re.findall(r'Name:\s+'+k+r'_([0-9.]+)',need)),default=())
        if v>cap:sys.exit('Latest ABI limit exceeded: '+p+' '+k+str(v))
        versions[k]=v
    if not versions['GLIBC']:sys.exit('No glibc imports detected: '+p)
    print('PASS: Linux Latest direct imports',p,versions,flush=True)
    if versions['GLIBC']>(2,39):sys.exit('Linux LTS direct glibc requirement exceeds 2.39: '+p)
    print('PASS: Linux LTS direct symbol limits',p)
ENDPY
python3 -I ci/woody/bundle.py linux
