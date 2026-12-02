// SPDX-License-Identifier: BSD-2-Clause
// Original U8 -> fresh OpenJPEG-ABI encoder -> caller-owned codestream.
#include <windows.h>
#include <openjpeg.h>
#include <algorithm>
#include <chrono>
#include <cmath>
#include <cstdint>
#include <cstdio>
#include <filesystem>
#include <fstream>
#include <iostream>
#include <stdexcept>
#include <string>
#include <vector>

using Bytes = std::vector<unsigned char>;
static Bytes read(const wchar_t* path) {
    std::ifstream file(std::filesystem::path(path), std::ios::binary);
    if (!file) throw std::runtime_error("cannot read input");
    return Bytes(std::istreambuf_iterator<char>(file), {});
}
static void write(const wchar_t* path, const Bytes& bytes) {
    std::ofstream file(std::filesystem::path(path), std::ios::binary);
    file.write(reinterpret_cast<const char*>(bytes.data()), bytes.size());
    if (!file) throw std::runtime_error("cannot write output");
}
struct Api {
    HMODULE module{};
#define API_LIST(X) \
 X(opj_version) X(opj_set_default_encoder_parameters) X(opj_image_create) X(opj_image_destroy) \
 X(opj_create_compress) X(opj_setup_encoder) X(opj_start_compress) X(opj_encode) X(opj_end_compress) \
 X(opj_destroy_codec) X(opj_stream_create) X(opj_stream_destroy) X(opj_stream_set_user_data) \
 X(opj_stream_set_write_function) X(opj_stream_set_skip_function) X(opj_stream_set_seek_function) \
 X(opj_set_info_handler) X(opj_set_warning_handler) X(opj_set_error_handler) \
 X(opj_set_default_decoder_parameters) X(opj_create_decompress) X(opj_setup_decoder) \
 X(opj_read_header) X(opj_decode) X(opj_end_decompress) X(opj_stream_set_read_function) X(opj_stream_set_user_data_length)
#define FIELD(name) decltype(&name) name{};
    API_LIST(FIELD)
#undef FIELD
    explicit Api(const wchar_t* path) {
        module = LoadLibraryExW(path, nullptr, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS);
        if (!module) throw std::runtime_error("cannot load codec DLL");
#define LOAD(name) name = reinterpret_cast<decltype(name)>(GetProcAddress(module, #name)); if (!name) throw std::runtime_error("missing " #name);
        API_LIST(LOAD)
#undef LOAD
    }
    ~Api() { if (module) FreeLibrary(module); }
};
struct Buffer { Bytes data; std::size_t at = 0; };
static OPJ_SIZE_T put(void* bytes, OPJ_SIZE_T count, void* user) {
    auto& b = *static_cast<Buffer*>(user);
    if (count > (1u << 29) || b.at > (1u << 29) - count) return OPJ_SIZE_T(-1);
    if (b.at + count > b.data.size()) b.data.resize(b.at + count);
    std::copy_n(static_cast<unsigned char*>(bytes), count, b.data.data() + b.at); b.at += count; return count;
}
static OPJ_SIZE_T get(void* bytes, OPJ_SIZE_T count, void* user) {
    auto& b = *static_cast<Buffer*>(user);
    count = std::min(count, b.data.size() - b.at);
    if (!count) return OPJ_SIZE_T(-1);
    std::copy_n(b.data.data() + b.at, count, static_cast<unsigned char*>(bytes)); b.at += count; return count;
}
static OPJ_OFF_T skip(OPJ_OFF_T count, void* user) {
    auto& b = *static_cast<Buffer*>(user);
    if (count < 0 || std::uint64_t(count) > (1u << 29) || b.at + count > (1u << 29)) return -1;
    b.at += static_cast<std::size_t>(count); return count;
}
static OPJ_BOOL seek(OPJ_OFF_T at, void* user) {
    if (at < 0 || at > (1u << 29)) return OPJ_FALSE;
    static_cast<Buffer*>(user)->at = static_cast<std::size_t>(at); return OPJ_TRUE;
}
static OPJ_OFF_T read_skip(OPJ_OFF_T count, void* user) {
    auto& b = *static_cast<Buffer*>(user);
    if (count < 0 || std::uint64_t(count) > b.data.size() - b.at) return -1;
    b.at += static_cast<std::size_t>(count); return count;
}
static OPJ_BOOL read_seek(OPJ_OFF_T at, void* user) {
    auto& b = *static_cast<Buffer*>(user);
    if (at < 0 || std::uint64_t(at) > b.data.size()) return OPJ_FALSE;
    b.at = static_cast<std::size_t>(at); return OPJ_TRUE;
}
static void quiet(const char*, void*) {}
struct Handles {
    Api& api; opj_codec_t* codec{}; opj_stream_t* stream{}; opj_image_t* image{};
    ~Handles() {
        if (stream) api.opj_stream_destroy(stream);
        if (codec) api.opj_destroy_codec(codec);
        if (image) api.opj_image_destroy(image);
    }
    void handlers() {
        api.opj_set_info_handler(codec, quiet, nullptr);
        api.opj_set_warning_handler(codec, quiet, nullptr);
        api.opj_set_error_handler(codec, quiet, nullptr);
    }
};
static Bytes encode(Api& api, const Bytes& raw, int w, int h, int c, bool lossless, float ratio) {
    Handles handles{api};
    std::vector<opj_image_cmptparm_t> cp(c);
    for (auto& p : cp) { p.dx = p.dy = 1; p.w = w; p.h = h; p.prec = 8; }
    handles.image = api.opj_image_create(c, cp.data(), c >= 3 ? OPJ_CLRSPC_SRGB : OPJ_CLRSPC_GRAY);
    if (!handles.image) throw std::runtime_error("image allocation failed");
    handles.image->x1 = w; handles.image->y1 = h;
    for (int k = 0; k < c; ++k) for (std::size_t i = 0; i < std::size_t(w) * h; ++i) handles.image->comps[k].data[i] = raw[i*c+k];
    opj_cparameters_t params{}; api.opj_set_default_encoder_parameters(&params);
    params.cod_format = 0; params.prog_order = OPJ_RLCP;
    params.cblockw_init = params.cblockh_init = 64;
    params.irreversible = lossless ? 0 : 1; params.cp_disto_alloc = 1;
    params.tcp_numlayers = 1; params.tcp_rates[0] = lossless ? 0.f : ratio;
    params.tcp_mct = c >= 3 ? 1 : 0;
    params.numresolution = 1;
    for (int side = std::min(w,h); side >= 2 && params.numresolution < 6; side /= 2) ++params.numresolution;
    handles.codec = api.opj_create_compress(OPJ_CODEC_J2K);
    if (!handles.codec) throw std::runtime_error("encoder allocation failed");
    handles.handlers();
    if (!api.opj_setup_encoder(handles.codec, &params, handles.image)) throw std::runtime_error("encoder setup refused");
    Buffer buffer;
    handles.stream = api.opj_stream_create(65536, OPJ_FALSE);
    if (!handles.stream) throw std::runtime_error("stream allocation failed");
    api.opj_stream_set_user_data(handles.stream, &buffer, nullptr);
    api.opj_stream_set_write_function(handles.stream, put);
    api.opj_stream_set_skip_function(handles.stream, skip);
    api.opj_stream_set_seek_function(handles.stream, seek);
    if (!api.opj_start_compress(handles.codec, handles.image, handles.stream) ||
        !api.opj_encode(handles.codec, handles.stream) || !api.opj_end_compress(handles.codec, handles.stream)) throw std::runtime_error("encode refused");
    buffer.data.resize(buffer.at);
    return std::move(buffer.data);
}
static Bytes decode(Api& api, Bytes input, int w, int h, int c) {
    Handles handles{api};
    Buffer buffer{std::move(input)};
    handles.codec = api.opj_create_decompress(OPJ_CODEC_J2K);
    if (!handles.codec) throw std::runtime_error("decoder allocation failed");
    handles.handlers();
    opj_dparameters_t params{}; api.opj_set_default_decoder_parameters(&params);
    if (!api.opj_setup_decoder(handles.codec, &params)) throw std::runtime_error("decoder setup failed");
    handles.stream = api.opj_stream_create(65536, OPJ_TRUE);
    if (!handles.stream) throw std::runtime_error("stream allocation failed");
    api.opj_stream_set_user_data(handles.stream, &buffer, nullptr);
    api.opj_stream_set_user_data_length(handles.stream, buffer.data.size());
    api.opj_stream_set_read_function(handles.stream, get);
    api.opj_stream_set_skip_function(handles.stream, read_skip);
    api.opj_stream_set_seek_function(handles.stream, read_seek);
    if (!api.opj_read_header(handles.stream, handles.codec, &handles.image) || !api.opj_decode(handles.codec, handles.stream, handles.image) ||
        !api.opj_end_decompress(handles.codec, handles.stream)) throw std::runtime_error("roundtrip decode refused");
    if (handles.image->numcomps != c) throw std::runtime_error("decoded components differ");
    Bytes raw(std::size_t(w)*h*c);
    for (int k = 0; k < c; ++k) {
        const auto& comp = handles.image->comps[k];
        if (comp.w != w || comp.h != h || comp.prec != 8 || comp.sgnd) throw std::runtime_error("decoded geometry differs");
        for (std::size_t i = 0; i < std::size_t(w)*h; ++i) {
            if (comp.data[i] < 0 || comp.data[i] > 255) throw std::runtime_error("decoded sample outside U8");
            raw[i*c+k] = static_cast<unsigned char>(comp.data[i]);
        }
    }
    return raw;
}
int wmain(int argc, wchar_t** argv) {
    SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX);
    _putenv_s("OPJ_NUM_THREADS", "");
    try {
        if (argc != 9) throw std::runtime_error("usage: encode_native DLL INPUT OUTPUT W H C lossless|lossy|decode RATIO");
        Api api(argv[1]);
        const int w = std::stoi(argv[4]), h = std::stoi(argv[5]), c = std::stoi(argv[6]);
        if (w < 1 || h < 1 || w > 4096 || h > 4096 || c < 1 || c > 4) throw std::runtime_error("invalid geometry");
        const std::wstring mode(argv[7]);
        auto raw = read(argv[2]);
        if (mode == L"decode") { write(argv[3], decode(api, std::move(raw),w,h,c)); return 0; }
        if (mode != L"lossless" && mode != L"lossy") throw std::runtime_error("invalid mode");
        const bool lossless = mode == L"lossless";
        const float ratio = std::stof(argv[8]);
        if (!std::isfinite(ratio) || (!lossless && ratio <= 1)) throw std::runtime_error("invalid ratio");
        if (raw.size() != std::size_t(w)*h*c) throw std::runtime_error("raw size differs from geometry");
        auto request = [&] { return encode(api,raw,w,h,c,lossless,ratio); };
        const auto reference = request(); write(argv[3], reference);
        std::fprintf(stderr, "codec_version=%s\n", api.opj_version());
        std::cout << "{\"ready\":true,\"bytes\":" << reference.size() << "}" << std::endl;
        int count, warm;
        while (std::cin >> count >> warm) {
            if (count < 1 || count > 100000 || warm < 0 || warm > 1000) throw std::runtime_error("invalid batch");
            if (request() != reference) throw std::runtime_error("codestream changed before timing");
            for (int i = 0; i < warm; ++i) request();
            auto start = std::chrono::steady_clock::now();
            for (int i = 0; i < count; ++i) request();
            auto us = std::chrono::duration<double,std::micro>(std::chrono::steady_clock::now()-start).count()/count;
            if (request() != reference) throw std::runtime_error("codestream changed after timing");
            std::printf("{\"us\":%.9f,\"validated\":true}\n",us); std::fflush(stdout);
        }
        return 0;
    } catch(const std::exception& e) { std::fprintf(stderr,"%s\n",e.what()); return 1; }
}
