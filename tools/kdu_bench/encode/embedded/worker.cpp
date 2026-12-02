// SPDX-License-Identifier: BSD-2-Clause
// Exact-build Firestorm encoder adapter. Experimental until independent smoke passes.
// No SDK implementation is copied; calls remain in the user's pinned binary.
#define wmain inherited_decode_probe_entry
#include "../../decode_probe.cpp"
#undef wmain
#include <cmath>
#include <cstddef>
#include <limits>

namespace embedded_encode {
constexpr const char* private_sha = "dcd2a3726a3ad382681d55c14eec0120fbc5ba4c93279440cc7089f3ec4927da";

// Layouts from encodeImpl's inline construction at 0x1cd3f60 and 0x1cd41f7,
// confirmed by public LLKDUMemIn/LLKDUMemTarget source and original get/destructor.
struct ImageInput {
    void* vptr;
    const unsigned char* data;
    int first_component, components, rows, columns, alignment;
    int precision[3];
    void* incomplete;
    void* free_lines;
    int unread_rows;
    std::uint32_t position, bytes;
};
static_assert(sizeof(ImageInput) == 0x50);
static_assert(offsetof(ImageInput, components) == 0x14);
static_assert(offsetof(ImageInput, incomplete) == 0x30);
static_assert(offsetof(ImageInput, unread_rows) == 0x40);
static_assert(offsetof(ImageInput, position) == 0x44);
struct OutputTarget {
    void* vptr;
    unsigned char* data;
    std::uint32_t capacity, position;
    std::uint32_t* output_bytes;
};
static_assert(sizeof(OutputTarget) == 0x20);
static_assert(offsetof(OutputTarget, output_bytes) == 0x18);

template<class T> struct alignas(16) Guarded {
    std::array<unsigned char,64> before;
    T value{};
    std::array<unsigned char,64> after;
    Guarded() { before.fill(0xcd); after.fill(0xcd); }
    void check() const {
        const auto clean = [](auto byte){ return byte == 0xcd; };
        if (!std::all_of(before.begin(),before.end(),clean) || !std::all_of(after.begin(),after.end(),clean))
            throw std::runtime_error("Object guard overwritten");
    }
};
struct alignas(16) SizStorage { unsigned char bytes[0xa0]{}; };
static_assert(sizeof(SizStorage) == 0xa0);

struct Encoder {
    HMODULE module;
    std::uintptr_t base;
    Codec startup; // Same already-verified isolated codec initializer subset as decode.
    void (*siz_create)(void*);
    void (*siz_destroy)(void*);
    void (*set_int)(void*,const char*,int,int,int);
    void (*set_bool)(void*,const char*,int,int,bool);
    void (*siz_finalize)(void*,bool);
    void (*stream_create)(void**,void*,void*,void*,int,std::int64_t,void*,void*);
    void (*stream_destroy)(void**);
    void* (*access_siz)(void**);
    bool (*parse)(void*,const char*);
    void (*finalize_all)(void*,bool);
    void (*set_components)(void**,int,const int*);
    std::int64_t (*analysis_create)(void**,void*,void*,void*,void*,int,void*,int,void*,const void*,void*);
    void (*analysis_destroy)(void**,void*);
    void (*flush)(void**,std::int64_t*,int,std::uint16_t*,bool,bool,double,void*,int);
    void (*input_destroy)(void*);
    bool (*input_get)(void*,int,void*,int);
    void (*colour_weights)(void*);

    template<class T> T exported(const char* name,std::uintptr_t expected_rva) {
        const auto address = GetProcAddress(module,name);
        if (reinterpret_cast<std::uintptr_t>(address) != base + expected_rva)
            throw std::runtime_error(std::string("Pinned export mismatch: ")+name);
        return reinterpret_cast<T>(address);
    }
    explicit Encoder(HMODULE image) : module(image),base(reinterpret_cast<std::uintptr_t>(image)),startup(image) {
        // The decoder startup subset omits the Part-1 MQ encoder transition
        // table. This next original CRT entry builds it; verify_binary.py pins
        // both its CRT-array position and its jump to the examined initializer.
        reinterpret_cast<void(*)()>(base+0xf3890)();
        siz_create = exported<decltype(siz_create)>("??0siz_params@kdu_core@@QEAA@XZ",0x220fa30);
        siz_destroy = exported<decltype(siz_destroy)>("??1siz_params@kdu_core@@UEAA@XZ",0x220fde0);
        set_int = exported<decltype(set_int)>("?set@kdu_params@kdu_core@@QEAAXPEBDHHH@Z",0x22308a0);
        set_bool = exported<decltype(set_bool)>("?set@kdu_params@kdu_core@@QEAAXPEBDHH_N@Z",0x2230fd0);
        siz_finalize = exported<decltype(siz_finalize)>("?finalize@siz_params@kdu_core@@MEAAX_N@Z",0x22218a0);
        stream_create = exported<decltype(stream_create)>("?create@kdu_codestream@kdu_core@@QEAAXPEAVsiz_params@2@PEAVkdu_compressed_target@2@PEAUkdu_dims@2@H_JPEAVkdu_thread_env@2@PEAVkdu_membroker@2@@Z",0x21d8e70);
        stream_destroy = exported<decltype(stream_destroy)>("?destroy@kdu_codestream@kdu_core@@QEAAXXZ",0x21ddb70);
        access_siz = exported<decltype(access_siz)>("?access_siz@kdu_codestream@kdu_core@@QEAAPEAVsiz_params@2@XZ",0x21d08d0);
        parse = exported<decltype(parse)>("?parse_string@kdu_params@kdu_core@@QEAA_NPEBD@Z",0x222a220);
        finalize_all = exported<decltype(finalize_all)>("?finalize_all@kdu_params@kdu_core@@QEAAX_N@Z",0x22263e0);
        set_components = exported<decltype(set_components)>("?set_components_of_interest@kdu_tile@kdu_core@@QEAAXHPEBH@Z",0x2261c00);
        analysis_create = exported<decltype(analysis_create)>("?create@kdu_multi_analysis@kdu_core@@QEAA_JVkdu_codestream@2@Vkdu_tile@2@PEAVkdu_thread_env@2@PEAVkdu_thread_queue@2@HPEAVkdu_roi_image@2@HPEAVkdu_sample_allocator@2@PEBVkdu_push_pull_params@2@PEAVkdu_membroker@2@@Z",0x21fa180);
        analysis_destroy = exported<decltype(analysis_destroy)>("?destroy@kdu_multi_analysis@kdu_core@@QEAAXPEAVkdu_thread_env@2@@Z",0x21ddbb0);
        flush = exported<decltype(flush)>("?flush@kdu_codestream@kdu_core@@QEAAXPEA_JHPEAG_N2NPEAVkdu_thread_env@2@H@Z",0x21e05a0);
        // Non-exported helpers are pinned by the whole-image digest and checked
        // static call/vtable edges in verify_binary.py, not guessed by name.
        input_destroy = reinterpret_cast<decltype(input_destroy)>(base+0x1cd6460);
        input_get = reinterpret_cast<decltype(input_get)>(base+0x1cd6580);
        colour_weights = reinterpret_cast<decltype(colour_weights)>(base+0x1cd4980);
        if (reinterpret_cast<std::uintptr_t>(reinterpret_cast<void**>(base+0x2dfbd30)[1]) != base+0x1cd6580)
            throw std::runtime_error("Input line-fill vtable mismatch");
    }

    Bytes encode(const Bytes& raw,int width,int height,int channels,bool lossless,double ratio) {
        if (width<1 || height<1 || width>4096 || height>4096 || channels<1 || channels>4 ||
            raw.size()!=std::size_t(width)*height*channels || !std::isfinite(ratio) || (!lossless && ratio<=1))
            throw std::runtime_error("Unsupported input/ratio");
        // A bounded target larger than the viewer's raw-size guess avoids
        // conflating incompressible-input refusal with codec correctness.
        const std::size_t capacity = raw.size()*2 + 65536;
        Bytes output(capacity+128,0xcd);
        std::uint32_t produced = 0;
        Guarded<OutputTarget> target;
        target.value = {reinterpret_cast<void*>(base+0x2dfbb48),output.data()+64,
                        static_cast<std::uint32_t>(capacity),0,&produced};
        Guarded<ImageInput> input;
        input.value.vptr = reinterpret_cast<void*>(base+0x2dfbd30);
        input.value.data = raw.data(); input.value.components=channels;
        input.value.rows=height; input.value.columns=width; input.value.unread_rows=height;
        input.value.bytes=static_cast<std::uint32_t>(raw.size());
        struct InputGuard { Encoder& e; ImageInput* p; ~InputGuard(){ e.input_destroy(p); } } input_guard{*this,&input.value};
        Guarded<SizStorage> siz;
        siz_create(&siz.value);
        struct SizGuard { Encoder& e; void* p; ~SizGuard(){e.siz_destroy(p);} } siz_guard{*this,&siz.value};
        set_int(&siz.value,"Scomponents",0,0,channels);
        for (int c=0;c<channels;++c) {
            set_int(&siz.value,"Sdims",c,0,height); set_int(&siz.value,"Sdims",c,1,width);
            set_int(&siz.value,"Sprecision",c,0,8); set_bool(&siz.value,"Ssigned",c,0,false);
        }
        siz_finalize(&siz.value,false);
        void* stream = nullptr;
        struct StreamGuard { Encoder& e; void** p; ~StreamGuard(){if(*p)e.stream_destroy(p);} } stream_guard{*this,&stream};
        stream_create(&stream,&siz.value,&target.value,nullptr,0,0,nullptr,nullptr);
        void* parameters=access_siz(&stream);
        if (channels>=3) colour_weights(parameters);
        int levels=0; for (int side=std::min(width,height);side>=2 && levels<5;side/=2) ++levels;
        for (const auto& text: {std::string("Clayers=1"),std::string("Corder=RLCP"),std::string("Cblk={64,64}"),
                                std::string("Clevels=")+std::to_string(levels),
                                std::string("Creversible=")+(lossless?"yes":"no"),
                                std::string("Cycc=")+(channels>=3?"yes":"no")}) {
            if (!parse(parameters,text.c_str())) throw std::runtime_error("Encoder parameter refused: "+text);
        }
        finalize_all(parameters,false);
        // Input contract is top-down; unlike viewer's bottom-up raw, no vflip.
        Dims tiles{}; startup.tiles(&stream,&tiles);
        if (tiles.w!=1 || tiles.h!=1) throw std::runtime_error("Expected one encode tile");
        void* tile=nullptr;
        const std::uint64_t coordinates=std::uint32_t(tiles.y)|(std::uint64_t(std::uint32_t(tiles.x))<<32);
        startup.open_tile(&stream,&tile,coordinates,nullptr);
        set_components(&tile,channels,nullptr);
        void* engine=nullptr;
        struct EngineGuard { Encoder& e; void** p; ~EngineGuard(){if(*p)e.analysis_destroy(p,nullptr);} } engine_guard{*this,&engine};
        analysis_create(&engine,stream,tile,nullptr,nullptr,0,nullptr,1,nullptr,nullptr,nullptr);
        if (!engine) throw std::runtime_error("Analysis engine was not created");
        // encodeImpl calls this same implementation-vtable slot at 0x1cd4678
        // and 0x1cd46d9. No SDK inline-object layout is guessed here.
        using Exchange = void*(*)(void*,int,void*,void*);
        const auto exchange=reinterpret_cast<Exchange>((*reinterpret_cast<void***>(engine))[3]);
        for (int row=0;row<height;++row) for (int c=0;c<channels;++c) {
            void* line=exchange(engine,c,nullptr,nullptr);
            if (!line || *static_cast<int*>(line)!=width) throw std::runtime_error("Unexpected analysis line width");
            if (!input_get(&input.value,c,line,0)) throw std::runtime_error("Original line reader refused input");
            exchange(engine,c,line,nullptr);
        }
        if (input.value.unread_rows!=0 || input.value.position!=raw.size()) throw std::runtime_error("Input was not fully consumed");
        std::int64_t layer_bytes=lossless?0:std::max<std::int64_t>(1,static_cast<std::int64_t>(raw.size()/ratio));
        flush(&stream,&layer_bytes,1,nullptr,true,true,0.,nullptr,0);
        input.check(); siz.check(); target.check();
        if (!std::all_of(output.begin(),output.begin()+64,[](auto x){return x==0xcd;}) ||
            !std::all_of(output.end()-64,output.end(),[](auto x){return x==0xcd;})) throw std::runtime_error("Output guard overwritten");
        if (produced>capacity || produced<4 || output[64]!=0xff || output[65]!=0x4f ||
            output[64+produced-2]!=0xff || output[64+produced-1]!=0xd9) throw std::runtime_error("Incomplete output codestream");
        return Bytes(output.begin()+64,output.begin()+64+produced);
    }
};
} // namespace embedded_encode

int wmain(int argc,wchar_t** argv) {
    SetErrorMode(SEM_FAILCRITICALERRORS|SEM_NOGPFAULTERRORBOX);
    try {
        // Validation-only until independent lossless/quality smoke has passed.
        if (argc!=10 || std::wstring(argv[9])!=L"--validation-only")
            throw std::runtime_error("usage: kdu_encode_smoke PRIVATE.dll INPUT.raw OUTPUT.j2k W H C lossless|lossy RATIO --validation-only");
        if (sha256(read_file(argv[1]))!=embedded_encode::private_sha) throw std::runtime_error("Unrecognized exact-build private image");
        auto module=LoadLibraryExW(argv[1],nullptr,LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR|LOAD_LIBRARY_SEARCH_DEFAULT_DIRS);
        if (!module) throw std::runtime_error("Cannot load private image");
        embedded_encode::Encoder encoder(module);
        const auto raw=read_file(argv[2]);
        const int width=std::stoi(argv[4]),height=std::stoi(argv[5]),channels=std::stoi(argv[6]);
        const std::wstring mode(argv[7]);
        if(mode!=L"lossless" && mode!=L"lossy") throw std::runtime_error("Unknown mode");
        const bool lossless=mode==L"lossless";
        const double ratio=std::stod(argv[8]);
        const auto encoded=encoder.encode(raw,width,height,channels,lossless,ratio);
        if (encoder.encode(raw,width,height,channels,lossless,ratio)!=encoded) throw std::runtime_error("Fresh encode is not repeatable");
        std::ofstream output(std::filesystem::path(argv[3]),std::ios::binary);
        output.write(reinterpret_cast<const char*>(encoded.data()),encoded.size()); output.close();
        if(!output) throw std::runtime_error("Cannot write encoded output");
        std::printf("{\"encoded\":true,\"experimental\":true,\"timed\":false,\"bytes\":%zu}\n",encoded.size()); std::fflush(stdout);
        ExitProcess(0);
    } catch(const std::exception& error) { std::fprintf(stderr,"%s\n",error.what()); }
    catch(...) { std::fprintf(stderr,"Embedded encoder exception\n"); }
    ExitProcess(4);
}
