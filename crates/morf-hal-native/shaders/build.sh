#!/bin/sh
# Regenerates the checked-in SPIR-V 1.3 assembly (`*.spvasm`) from the GLSL sources.
# Needs glslangValidator and SPIRV-Tools; the crate itself assembles the text with zero deps.
set -eu
cd "$(dirname "$0")"
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
for s in quad.vert quad.frag post.vert post.frag stroke.vert stroke.frag; do
    glslangValidator -V --target-env vulkan1.1 -o "$tmp/$s.spv" "$s" >/dev/null
    spirv-opt -O --strip-debug --compact-ids --target-env=vulkan1.1 "$tmp/$s.spv" -o "$tmp/$s.opt.spv"
    spirv-dis --no-header --no-indent "$tmp/$s.opt.spv" -o "$s.spvasm"
done
