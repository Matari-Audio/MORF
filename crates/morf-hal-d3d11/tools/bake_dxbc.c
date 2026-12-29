// Bakes the built-in shaders in `shaders/*.hlsl` to `shaders/dxbc/*.dxbc`.
//
// Run it after every change to those files. It needs Microsoft's `d3dcompiler_47.dll`, which is in
// System32 on Windows. Under Wine, put that DLL next to the exe: Wine's own compiler is not the same.
//
//   x86_64-w64-mingw32-gcc -O2 tools/bake_dxbc.c -o bake_dxbc.exe
//   WINEDLLOVERRIDES=d3dcompiler_47=n wine bake_dxbc.exe shaders
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <windows.h>

typedef struct { const char *name, *def; } Macro;
typedef struct Blob Blob;
typedef struct {
    void *query, *add_ref;
    ULONG(WINAPI *release)(Blob *);
    void *(WINAPI *data)(Blob *);
    SIZE_T(WINAPI *size)(Blob *);
} BlobVtbl;
struct Blob { const BlobVtbl *v; };
typedef HRESULT(WINAPI *Compile)(const void *, SIZE_T, const char *, const Macro *, void *,
                                 const char *, const char *, UINT, UINT, Blob **, Blob **);
typedef HRESULT(WINAPI *Strip)(const void *, SIZE_T, UINT, Blob **);

static const struct { const char *out, *src, *entry, *target; Macro defs[3]; } SHADERS[] = {
    {"quad_vs", "quad", "VSMain", "vs_5_0", {{0}}},
    {"quad_ps_clip0", "quad", "PSMain", "ps_5_0", {{"HAS_CLIP", "0"}}},
    {"quad_ps_clip1", "quad", "PSMain", "ps_5_0", {{"HAS_CLIP", "1"}}},
    {"stroke_vs", "stroke", "StrokeVS", "vs_5_0", {{0}}},
    {"stroke_ps_clip0_grad0", "stroke", "StrokePS", "ps_5_0", {{"HAS_CLIP", "0"}, {"STROKE_GRAD", "0"}}},
    {"stroke_ps_clip1_grad0", "stroke", "StrokePS", "ps_5_0", {{"HAS_CLIP", "1"}, {"STROKE_GRAD", "0"}}},
    {"stroke_ps_clip0_grad1", "stroke", "StrokePS", "ps_5_0", {{"HAS_CLIP", "0"}, {"STROKE_GRAD", "1"}}},
    {"stroke_ps_clip1_grad1", "stroke", "StrokePS", "ps_5_0", {{"HAS_CLIP", "1"}, {"STROKE_GRAD", "1"}}},
    {"post_vs", "post", "PostVS", "vs_5_0", {{0}}},
    {"post_ps", "post", "PostPS", "ps_5_0", {{0}}},
};
enum { STRICT_O3 = (1 << 11) | (1 << 15), STRIP_REFLECTION_AND_DEBUG = 1 | 2 };

static char src[1 << 20];
static size_t read_file_into(const char *path, char *dst, size_t cap) {
    FILE *f = fopen(path, "rb");
    if (!f) { fprintf(stderr, "cannot read %s\n", path); exit(1); }
    size_t n = fread(dst, 1, cap, f);
    fclose(f);
    return n;
}
static size_t read_source(const char *dir, const char *math_path, const char *name) {
    static const char prefix[] = "#define MORF_SHADER_HLSL 1\n";
    size_t pos = sizeof(prefix) - 1;
    memcpy(src, prefix, pos);
    pos += read_file_into(math_path, src + pos, sizeof src - pos - 2);
    src[pos++] = '\n';
    char path[MAX_PATH];
    snprintf(path, sizeof path, "%s/%s.hlsl", dir, name);
    pos += read_file_into(path, src + pos, sizeof src - pos);
    return pos;
}

int main(int argc, char **argv) {
    const char *dir = argc > 1 ? argv[1] : "shaders";
    char default_math[MAX_PATH];
    snprintf(default_math, sizeof default_math, "%s/../../morf-hal-core/shaders/morf_math.h", dir);
    const char *math_path = argc > 2 ? argv[2] : default_math;
    HMODULE dll = LoadLibraryA("d3dcompiler_47.dll");
    Compile compile = dll ? (Compile)(void *)GetProcAddress(dll, "D3DCompile") : 0;
    Strip strip = dll ? (Strip)(void *)GetProcAddress(dll, "D3DStripShader") : 0;
    if (!compile || !strip) { fprintf(stderr, "d3dcompiler_47.dll not usable\n"); return 1; }
    char path[MAX_PATH];
    for (size_t i = 0; i < sizeof SHADERS / sizeof *SHADERS; i++) {
        size_t n = read_source(dir, math_path, SHADERS[i].src);
        Blob *code = 0, *err = 0, *out = 0;
        HRESULT hr = compile(src, n, "morf_d3d11.hlsl", SHADERS[i].defs, 0, SHADERS[i].entry,
                             SHADERS[i].target, STRICT_O3, 0, &code, &err);
        if (FAILED(hr) || FAILED(strip(code->v->data(code), code->v->size(code), STRIP_REFLECTION_AND_DEBUG, &out))) {
            fprintf(stderr, "%s: %s\n", SHADERS[i].out, err ? (char *)err->v->data(err) : "failed");
            return 1;
        }
        snprintf(path, sizeof path, "%s/dxbc/%s.dxbc", dir, SHADERS[i].out);
        FILE *f = fopen(path, "wb");
        if (!f || fwrite(out->v->data(out), 1, out->v->size(out), f) != out->v->size(out)) return 1;
        fclose(f);
        printf("%-24s %6u bytes\n", SHADERS[i].out, (unsigned)out->v->size(out));
    }
    // Same hash as `builtin_shader_fingerprint` (including shared morf_math.h): a unit test compares the two.
    uint64_t h = 0xcbf29ce484222325u;
    const char *order[] = {"quad", "post", "stroke"};
    for (int s = 0; s < 3; s++) {
        size_t n = read_source(dir, math_path, order[s]);
        for (size_t i = 0; i < n; i++) {
            if (src[i] != '\r') h = (h ^ (uint8_t)src[i]) * 0x100000001b3u;
        }
        h ^= 0xff;
    }
    snprintf(path, sizeof path, "%s/dxbc/FINGERPRINT", dir);
    FILE *f = fopen(path, "wb");
    if (!f) return 1;
    fprintf(f, "%016llx", (unsigned long long)h);
    fclose(f);
    return 0;
}
