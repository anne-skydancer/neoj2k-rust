// SPDX-License-Identifier: BSD-2-Clause
// Persistent process, fresh decoder per request. Tab-delimited UTF-8 control protocol.
#define wmain standalone_probe_entry
#include "decode_probe.cpp"
#undef wmain
#include <neoj2k/neoj2k.h>
#include <openjpeg.h>
#include <iostream>
#include <sstream>
#include <memory>
#include <cmath>

std::wstring wide(const std::string& s) {
    int n = MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, s.data(), int(s.size()), nullptr, 0);
    if (!n) throw std::runtime_error("Invalid UTF-8 path");
    std::wstring result(n, 0);
    MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, s.data(), int(s.size()), result.data(), n);
    return result;
}
std::string escaped(const std::string& s) {
    std::string r;
    for (unsigned char c : s) {
        if (c == '"' || c == '\\') { r += '\\'; r += char(c); }
        else if (c < 32) r += ' ';
        else r += char(c);
    }
    return r;
}
void quiet_opj(const char*, void*) {}

struct Case {
    std::string actor;
    Codec* kdu;
    Bytes input, storage, expected;
    int width = 0, height = 0, channels = 0;
    std::vector<nj2k_plane_t> planes;

    void guards() {
        if (!std::all_of(storage.begin(), storage.begin()+64, [](auto b){return b==0xcd;}) ||
            !std::all_of(storage.end()-64, storage.end(), [](auto b){return b==0xcd;}))
            throw std::runtime_error("Output guard overwritten");
    }
    void decode() {
        if (actor == "kdu") {
            Dims d{}; int c{};
            kdu->decode(input, storage, d, c);
            if (d.w != width || d.h != height || c != channels) throw std::runtime_error("Kakadu geometry differs");
        } else if (actor == "cpp" || actor == "control") {
            auto codec = nj2k_create_decompress(NJ2K_CODEC_J2K);
            if (!codec) throw std::runtime_error("C++ create failed");
            struct Guard {nj2k_codec_t* c; ~Guard(){nj2k_destroy_codec(c);}} guard{codec};
            nj2k_dparameters_t p{}; nj2k_set_default_decoder_parameters(&p);
            nj2k_image_t image{};
            if (!nj2k_setup_decoder(codec, &p) || !nj2k_read_header_memory(codec, input.data(), input.size(), &image))
                throw std::runtime_error("C++ header failed");
            if(!nj2k_decoder_set_strict_mode(codec,NJ2K_FALSE))throw std::runtime_error("C++ non-strict setup failed");
            if (image.numcomps != channels) throw std::runtime_error("C++ components differ");
            for (int c=0;c<channels;++c) if (image.comps[c].w != width || image.comps[c].h != height || image.comps[c].prec != 8 || image.comps[c].sgnd)
                throw std::runtime_error("C++ geometry differs");
            nj2k_output_t out{sizeof(out), NJ2K_SAMPLE_U8, static_cast<NJ2K_UINT32>(channels), planes.data()};
            if (!nj2k_decode_memory(codec, input.data(), input.size(), &out) || nj2k_get_status(codec) != NJ2K_OK)
                throw std::runtime_error("C++ decode incomplete or failed");
        } else {
            struct Memory {const Bytes& bytes; std::size_t pos=0;} memory{input};
            auto codec = opj_create_decompress(OPJ_CODEC_J2K);
            auto stream = opj_stream_create(65536, OPJ_TRUE);
            opj_image_t* image = nullptr;
            struct Guard {opj_codec_t* c; opj_stream_t* s; opj_image_t** i;
                ~Guard(){if(*i)opj_image_destroy(*i);if(s)opj_stream_destroy(s);if(c)opj_destroy_codec(c);}} guard{codec,stream,&image};
            if (!codec || !stream) throw std::runtime_error("OpenJPEG create failed");
            opj_set_info_handler(codec, quiet_opj, nullptr); opj_set_warning_handler(codec, quiet_opj, nullptr); opj_set_error_handler(codec, quiet_opj, nullptr);
            opj_stream_set_user_data(stream, &memory, nullptr); opj_stream_set_user_data_length(stream,input.size());
            opj_stream_set_read_function(stream, [](void* dst, OPJ_SIZE_T n, void* user)->OPJ_SIZE_T {
                auto& m=*static_cast<Memory*>(user); n=std::min(n,m.bytes.size()-m.pos); if(!n)return OPJ_SIZE_T(-1);
                std::memcpy(dst,m.bytes.data()+m.pos,n);m.pos+=n;return n;});
            opj_stream_set_skip_function(stream, [](OPJ_OFF_T n,void* user)->OPJ_OFF_T {
                auto& m=*static_cast<Memory*>(user);if(n<0 || std::uint64_t(n)>m.bytes.size()-m.pos)return -1;m.pos+=std::size_t(n);return n;});
            opj_stream_set_seek_function(stream, [](OPJ_OFF_T n,void* user)->OPJ_BOOL {
                auto& m=*static_cast<Memory*>(user);if(n<0 || std::uint64_t(n)>m.bytes.size())return OPJ_FALSE;m.pos=std::size_t(n);return OPJ_TRUE;});
            opj_dparameters_t p{}; opj_set_default_decoder_parameters(&p);
            if(!opj_setup_decoder(codec,&p) || !opj_decoder_set_strict_mode(codec,OPJ_FALSE) || !opj_read_header(stream,codec,&image))throw std::runtime_error("OpenJPEG header failed");
            if(image->numcomps!=channels)throw std::runtime_error("OpenJPEG components differ");
            for(int c=0;c<channels;++c) if(image->comps[c].w!=width || image->comps[c].h!=height || image->comps[c].prec!=8 || image->comps[c].sgnd)
                throw std::runtime_error("OpenJPEG geometry differs");
            if(!opj_decode(codec,stream,image) || !opj_end_decompress(codec,stream))throw std::runtime_error("OpenJPEG decode failed");
            for(int y=0;y<height;++y)for(int x=0;x<width;++x)for(int c=0;c<channels;++c)
                storage[64+(std::size_t(y)*width+x)*channels+c]=static_cast<unsigned char>(std::clamp(image->comps[c].data[std::size_t(y)*width+x],0,255));
        }
    }
    void verify() {
        std::fill(storage.begin(),storage.end(),0xcd); decode(); guards();
        if(!std::equal(expected.begin(),expected.end(),storage.begin()+64))throw std::runtime_error("Output is not repeatable");
    }
    void check() {
        guards();
        if(!std::equal(expected.begin(),expected.end(),storage.begin()+64))throw std::runtime_error("Output is not repeatable");
    }
    void load(const std::vector<std::string>& f) {
        if(f.size()!=6)throw std::runtime_error("load requires input, output, width, height, components");
        input=read_file(wide(f[1]).c_str()); width=std::stoi(f[3]);height=std::stoi(f[4]);channels=std::stoi(f[5]);
        if(width<1 || height<1 || width>8192 || height>8192 || channels<1 || channels>4 || input.size()>0x7fffffff)
            throw std::runtime_error("Outside verified adapter scope");
        storage.assign(std::size_t(width)*height*channels+128,0xcd);planes.clear();
        for(int c=0;c<channels;++c)planes.push_back({storage.data()+64+c,std::int64_t(width)*channels,static_cast<NJ2K_UINT32>(channels),static_cast<NJ2K_UINT32>(c)});
        decode();guards();expected.assign(storage.begin()+64,storage.end()-64);verify();
        std::ofstream out(std::filesystem::path(wide(f[2])),std::ios::binary);out.write(reinterpret_cast<const char*>(expected.data()),expected.size());
        if(!out)throw std::runtime_error("Cannot write decoded output");
    }
};

int wmain(int argc,wchar_t** argv) {
    SetErrorMode(SEM_FAILCRITICALERRORS|SEM_NOGPFAULTERRORBOX);
    _putenv_s("OPJ_NUM_THREADS", "");
    if(argc!=3)return 2;
    try {
        std::wstring a=argv[1];std::string actor;
        if(a==L"cpp")actor="cpp";else if(a==L"kdu")actor="kdu";else if(a==L"opj")actor="opj";else if(a==L"control")actor="control";
        if(actor!="cpp" && actor!="kdu" && actor!="opj" && actor!="control")throw std::runtime_error("Unknown actor");
        std::unique_ptr<Codec> kdu;
        if(actor=="kdu") {
            if(sha256(read_file(argv[2]))!="dcd2a3726a3ad382681d55c14eec0120fbc5ba4c93279440cc7089f3ec4927da")throw std::runtime_error("Wrong private binary");
            HMODULE module=LoadLibraryExW(argv[2],nullptr,LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR|LOAD_LIBRARY_SEARCH_DEFAULT_DIRS);
            if(!module)throw std::runtime_error("Cannot load private image: " + std::to_string(GetLastError()));kdu=std::make_unique<Codec>(module);
        }
        std::unique_ptr<Case> current;
        std::cout<<"{\"ready\":true}"<<std::endl;
        for(std::string line;std::getline(std::cin,line);) {
            try {
                std::vector<std::string> f;std::istringstream stream(line);for(std::string t;std::getline(stream,t,'\t');)f.push_back(t);
                if(!f.empty() && f[0]=="load") {
                    current.reset();auto next=std::make_unique<Case>();next->actor=actor;next->kdu=kdu.get();next->load(f);current=std::move(next);
                    std::cout<<"{\"loaded\":true,\"validated\":true}"<<std::endl;
                } else if(f.size()==3 && f[0]=="batch" && current) {
                    int n=std::stoi(f[1]), warm=std::stoi(f[2]);if(n<1 || n>100000 || warm<0 || warm>1000)throw std::runtime_error("Invalid batch");
                    current->check();for(int i=0;i<warm;++i)current->decode();
                    std::fill(current->storage.begin(),current->storage.end(),0xcd);
                    auto begin=std::chrono::steady_clock::now();for(int i=0;i<n;++i)current->decode();
                    double us=std::chrono::duration<double,std::micro>(std::chrono::steady_clock::now()-begin).count()/n;
                    current->check();std::printf("{\"us\":%.9f,\"validated\":true}\n",us);std::fflush(stdout);
                } else throw std::runtime_error("Invalid command or no loaded case");
            } catch(const std::exception& e) {current.reset();std::cout<<"{\"error\":\""<<escaped(e.what())<<"\"}"<<std::endl;}
            catch(...) {current.reset();std::cout<<"{\"error\":\"Native codec exception\"}"<<std::endl;}
        }
        current.reset();kdu.reset();ExitProcess(0);
    } catch(const std::exception& e) {std::fprintf(stderr,"%s\n",e.what());return 4;}
}
