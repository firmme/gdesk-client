// Native GPU surface proof of concept: real DXGI desktop -> D3D11 video
// processor -> hardware Media Foundation encoder. No raw CPU mapping.
// Standalone test, not part of the installed service. Emits metrics only.
#include <windows.h>
#include <mmsystem.h>
#include <d3d11.h>
#include <d3d11_4.h>
#include <dxgi1_2.h>
#include <mfapi.h>
#include <mfidl.h>
#include <mftransform.h>
#include <mferror.h>
#include <codecapi.h>
#include <icodecapi.h>
#include <wrl/client.h>
#include <chrono>
#include <cstdio>
#include <cstring>
#include <fcntl.h>
#include <io.h>
#include <cstdlib>
#include <deque>
#include <vector>
#include <algorithm>
#include <stdexcept>
using Microsoft::WRL::ComPtr;
static FILE* report=stdout;
static bool stream_mode=false;
static bool aud_mode=false;
static bool aud_written=false;
using Clock=std::chrono::steady_clock;
using namespace std::chrono_literals;
static void ck(HRESULT hr,const char* stage){if(FAILED(hr)){std::fprintf(stderr,"%s failed: 0x%08lx\n",stage,(unsigned long)hr);throw std::runtime_error(stage);}}
static long long us(Clock::time_point t){return std::chrono::duration_cast<std::chrono::microseconds>(Clock::now()-t).count();}
static void quant(const char* key,std::vector<long long> a){if(a.empty()){std::fprintf(report,"%s n=0\n",key);return;}std::sort(a.begin(),a.end());std::fprintf(report,"%s n=%zu p50_us=%lld p95_us=%lld max_us=%lld\n",key,a.size(),a[(a.size()-1)/2],a[(a.size()*95+99)/100-1],a.back());}
static DWORD fg(){DWORD p=0;GetWindowThreadProcessId(GetForegroundWindow(),&p);return p;}
static void scroll(DWORD pid,int delta){if(fg()!=pid)throw std::runtime_error("Chrome focus changed");INPUT x{};x.type=INPUT_MOUSE;x.mi.dwFlags=MOUSEEVENTF_WHEEL;x.mi.mouseData=(DWORD)delta;if(SendInput(1,&x,sizeof(x))!=1)throw std::runtime_error("wheel failed");}
struct Init { Init(){timeBeginPeriod(1);ck(CoInitializeEx(nullptr,COINIT_MULTITHREADED),"CoInitializeEx");ck(MFStartup(MF_VERSION,MFSTARTUP_FULL),"MFStartup");} ~Init(){MFShutdown();CoUninitialize();timeEndPeriod(1);} };
struct ActList{IMFActivate** p=nullptr;UINT32 n=0;~ActList(){for(UINT32 i=0;i<n;i++)p[i]->Release();CoTaskMemFree(p);}};
struct Grab { IDXGIOutputDuplication* d; bool held=false; ~Grab(){if(held)d->ReleaseFrame();} };
struct Slot { ComPtr<ID3D11Texture2D> nv12; ComPtr<ID3D11VideoProcessorOutputView> view; bool busy=false; Clock::time_point stamp; LONGLONG pts=0; };
static ComPtr<IMFMediaType> media(GUID subtype,int w,int h,int fps,int rate){ComPtr<IMFMediaType> t;ck(MFCreateMediaType(&t),"media type");ck(t->SetGUID(MF_MT_MAJOR_TYPE,MFMediaType_Video),"major");ck(t->SetGUID(MF_MT_SUBTYPE,subtype),"subtype");ck(MFSetAttributeSize(t.Get(),MF_MT_FRAME_SIZE,w,h),"size");ck(MFSetAttributeRatio(t.Get(),MF_MT_FRAME_RATE,fps,1),"fps");ck(MFSetAttributeRatio(t.Get(),MF_MT_PIXEL_ASPECT_RATIO,1,1),"aspect");ck(t->SetUINT32(MF_MT_INTERLACE_MODE,MFVideoInterlace_Progressive),"progressive");if(rate)ck(t->SetUINT32(MF_MT_AVG_BITRATE,rate),"bitrate");return t;}
struct Config { UINT output=0,w=1920,h=1080,fps=60,rate=12; };
// Test-only access-unit delimiter immediately following a complete encoded
// sample: let a raw Annex-B parser recognize the preceding AU without waiting
// for the next desktop update. Existing delimiters are removed, other NALs
// stay byte-identical. The actual GDesk wire format remains NUT.
static size_t prefix(const BYTE* data,size_t len,size_t at){
    if(at+3>len||data[at]!=0||data[at+1]!=0)return 0;
    if(at+4<=len&&data[at+2]==0&&data[at+3]==1)return 4;
    return data[at+2]==1?3:0;
}
static bool write_au(const BYTE* data,size_t len){
    if(!aud_mode)return std::fwrite(data,1,len,stdout)==len;
    static const BYTE aud[]={0,0,0,1,9,0xf0};
    if(!aud_written){if(std::fwrite(aud,1,sizeof(aud),stdout)!=sizeof(aud))return false;aud_written=true;}
    size_t pos=0;
    while(pos<len){
        const size_t n=prefix(data,len,pos);if(!n||pos+n>=len)return false;
        size_t end=pos+n+1;while(end<len&&!prefix(data,len,end))end++;
        if((data[pos+n]&31)!=9&&std::fwrite(data+pos,1,end-pos,stdout)!=end-pos)return false;
        pos=end;
    }
    return std::fwrite(aud,1,sizeof(aud),stdout)==sizeof(aud);
}
static int run(DWORD pid,int seconds,Config config){
    Init init; if(fg()!=pid)throw std::runtime_error("Chrome not foreground");
    ComPtr<IDXGIFactory1> factory;ck(CreateDXGIFactory1(IID_PPV_ARGS(&factory)),"factory");
    ComPtr<IDXGIAdapter1> adapter;ComPtr<IDXGIOutput> output;
    // Match GDesk global DXGI output indices, choose the adapter owning the output.
    UINT global=0;
    for(UINT a=0;factory->EnumAdapters1(a,&adapter)==S_OK;a++,adapter.Reset()){
        for(UINT o=0;adapter->EnumOutputs(o,&output)==S_OK;o++,global++,output.Reset()){
            DXGI_OUTPUT_DESC d{};if(SUCCEEDED(output->GetDesc(&d))&&d.AttachedToDesktop&&global==config.output)break;
        }if(output)break;
    }
    if(!adapter||!output)throw std::runtime_error("requested output unavailable");
    DXGI_ADAPTER_DESC1 ad{};ck(adapter->GetDesc1(&ad),"adapter desc");std::fprintf(report,"adapter vendor=0x%x\n",ad.VendorId);
    ComPtr<ID3D11Device> dev;ComPtr<ID3D11DeviceContext> ctx;D3D_FEATURE_LEVEL fl;
    ck(D3D11CreateDevice(adapter.Get(),D3D_DRIVER_TYPE_UNKNOWN,nullptr,D3D11_CREATE_DEVICE_BGRA_SUPPORT|D3D11_CREATE_DEVICE_VIDEO_SUPPORT,nullptr,0,D3D11_SDK_VERSION,&dev,&fl,&ctx),"D3D11 device");
    ComPtr<ID3D11Multithread> mt;if(SUCCEEDED(ctx.As(&mt)))mt->SetMultithreadProtected(TRUE);
    ComPtr<IDXGIOutput1> output1;ck(output.As(&output1),"output1");ComPtr<IDXGIOutputDuplication> dda;ck(output1->DuplicateOutput(dev.Get(),&dda),"duplicate");
    DXGI_OUTDUPL_DESC dd{};dda->GetDesc(&dd);const UINT sw=dd.ModeDesc.Width,sh=dd.ModeDesc.Height,w=config.w,h=config.h,fps=config.fps;std::fprintf(report,"source=%ux%u target=%ux%u\n",sw,sh,w,h);
    ComPtr<ID3D11VideoDevice> vd;ComPtr<ID3D11VideoContext> vc;ck(dev.As(&vd),"video device");ck(ctx.As(&vc),"video context");
    D3D11_VIDEO_PROCESSOR_CONTENT_DESC content{};content.InputFrameFormat=D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE;content.InputFrameRate={fps,1};content.InputWidth=sw;content.InputHeight=sh;content.OutputFrameRate={fps,1};content.OutputWidth=w;content.OutputHeight=h;content.Usage=D3D11_VIDEO_USAGE_OPTIMAL_SPEED;
    ComPtr<ID3D11VideoProcessorEnumerator> e;ck(vd->CreateVideoProcessorEnumerator(&content,&e),"video processor enum");UINT support=0;ck(e->CheckVideoProcessorFormat(DXGI_FORMAT_NV12,&support),"NV12 format support");if(!(support&D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_OUTPUT))throw std::runtime_error("NV12 video output unavailable");ComPtr<ID3D11VideoProcessor> vp;ck(vd->CreateVideoProcessor(e.Get(),0,&vp),"create VPP");
    D3D11_TEXTURE2D_DESC src{};src.Width=sw;src.Height=sh;src.MipLevels=1;src.ArraySize=1;src.Format=DXGI_FORMAT_B8G8R8A8_UNORM;src.SampleDesc.Count=1;src.Usage=D3D11_USAGE_DEFAULT;src.BindFlags=0;
    ComPtr<ID3D11Texture2D> bgra;ck(dev->CreateTexture2D(&src,nullptr,&bgra),"owned BGRA GPU surface");D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC iv{};iv.ViewDimension=D3D11_VPIV_DIMENSION_TEXTURE2D;ComPtr<ID3D11VideoProcessorInputView> inview;ck(vd->CreateVideoProcessorInputView(bgra.Get(),e.Get(),&iv,&inview),"VPP input view");
    Slot slots[2];for(auto& s:slots){D3D11_TEXTURE2D_DESC d{};d.Width=w;d.Height=h;d.MipLevels=1;d.ArraySize=1;d.Format=DXGI_FORMAT_NV12;d.SampleDesc.Count=1;d.Usage=D3D11_USAGE_DEFAULT;d.BindFlags=D3D11_BIND_RENDER_TARGET;ck(dev->CreateTexture2D(&d,nullptr,&s.nv12),"GPU NV12 surface");D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC v{};v.ViewDimension=D3D11_VPOV_DIMENSION_TEXTURE2D;ck(vd->CreateVideoProcessorOutputView(s.nv12.Get(),e.Get(),&v,&s.view),"VPP NV12 output view");}
    RECT sr{0,0,(LONG)sw,(LONG)sh},dr{0,0,(LONG)w,(LONG)h};vc->VideoProcessorSetStreamSourceRect(vp.Get(),0,TRUE,&sr);vc->VideoProcessorSetStreamDestRect(vp.Get(),0,TRUE,&dr);vc->VideoProcessorSetOutputTargetRect(vp.Get(),TRUE,&dr);
    D3D11_VIDEO_PROCESSOR_COLOR_SPACE inputCS{},outputCS{};inputCS.YCbCr_Matrix=1;outputCS.YCbCr_Matrix=1;outputCS.Nominal_Range=2;vc->VideoProcessorSetStreamColorSpace(vp.Get(),0,&inputCS);vc->VideoProcessorSetOutputColorSpace(vp.Get(),&outputCS);
    UINT token=0;ComPtr<IMFDXGIDeviceManager> manager;ck(MFCreateDXGIDeviceManager(&token,&manager),"device manager");ck(manager->ResetDevice(dev.Get(),token),"reset device manager");
    MFT_REGISTER_TYPE_INFO in{MFMediaType_Video,MFVideoFormat_NV12},out{MFMediaType_Video,MFVideoFormat_H264};ActList list;ck(MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER,MFT_ENUM_FLAG_HARDWARE|MFT_ENUM_FLAG_SORTANDFILTER,&in,&out,&list.p,&list.n),"enumerate hardware encoder");std::fprintf(report,"hardware encoders=%u\n",list.n);
    ComPtr<IMFTransform> enc;ComPtr<IMFMediaEventGenerator> events;ComPtr<IMFAttributes> attrs;
    for(UINT i=0;i<list.n;i++){
        ComPtr<IMFTransform> t;if(FAILED(list.p[i]->ActivateObject(IID_PPV_ARGS(&t))))continue;ComPtr<IMFAttributes> at;if(FAILED(t->GetAttributes(&at)))continue;UINT32 aware=0,async=0;at->GetUINT32(MF_SA_D3D11_AWARE,&aware);at->GetUINT32(MF_TRANSFORM_ASYNC,&async);std::fprintf(report,"MFT %u aware=%u async=%u\n",i,aware,async);if(!aware||!async)continue;
        if(FAILED(at->SetUINT32(MF_TRANSFORM_ASYNC_UNLOCK,TRUE)))continue;if(FAILED(t->ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER,(ULONG_PTR)manager.Get())))continue;if(FAILED(t.As(&events)))continue;enc=t;attrs=at;break;
    }
    if(!enc)throw std::runtime_error("no D3D11-aware async H264 hardware MFT");attrs->SetUINT32(MF_LOW_LATENCY,TRUE);
    const GUID codecIid={0x901db4c7,0x31ce,0x41a2,{0x85,0xdc,0x8f,0xa0,0xbf,0x41,0xb8,0xda}};ComPtr<ICodecAPI> codec;if(SUCCEEDED(enc->QueryInterface(codecIid,reinterpret_cast<void**>(codec.GetAddressOf())))){VARIANT x;VariantInit(&x);x.vt=VT_BOOL;x.boolVal=VARIANT_TRUE;codec->SetValue(&CODECAPI_AVLowLatencyMode,&x);x.vt=VT_UI4;x.ulVal=0;codec->SetValue(&CODECAPI_AVEncMPVDefaultBPictureCount,&x);}
    auto ot=media(MFVideoFormat_H264,w,h,fps,config.rate*1000000);ck(enc->SetOutputType(0,ot.Get(),0),"H264 output");auto it=media(MFVideoFormat_NV12,w,h,fps,0);ck(enc->SetInputType(0,it.Get(),0),"NV12 input");
    MFT_OUTPUT_STREAM_INFO osi{};ck(enc->GetOutputStreamInfo(0,&osi),"output info");std::fprintf(report,"output flags=0x%x buffer=%u\n",osi.dwFlags,osi.cbSize);ck(enc->ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,0),"begin stream");ck(enc->ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM,0),"start stream");
    POINT old{};GetCursorPos(&old);if(!stream_mode)SetCursorPos(sr.right/2,sr.bottom/2);struct Restore{POINT p;~Restore(){if(!stream_mode)SetCursorPos(p.x,p.y);}} restore{old};
    int need=0,submitted=0,encoded=0,changed=0,inputs=0,annexb=0;long long bytes=0;std::deque<int> pending;std::vector<long long> prep,encdelay,gaps;auto start=Clock::now(),next=start,last=start;bool first=true;auto until=start+std::chrono::seconds(seconds);auto capture_until=until+250ms;bool draining=false;
    while(Clock::now()<capture_until || !pending.empty()){
        if(Clock::now()>capture_until+2s)throw std::runtime_error("native tail did not drain");
        if(fg()!=pid)throw std::runtime_error("Chrome focus changed");auto now=Clock::now();if(!stream_mode&&now<until&&now>=next){scroll(pid,(std::chrono::duration_cast<std::chrono::milliseconds>(now-start).count()/1500)%2? -22:22);inputs++;next=now-next>16667us?now+16667us:next+16667us;}
        ComPtr<IMFMediaEvent> ev;while(events->GetEvent(MF_EVENT_FLAG_NO_WAIT,&ev)==S_OK){MediaEventType type;ck(ev->GetType(&type),"event type");HRESULT status;ck(ev->GetStatus(&status),"event status query");ck(status,"MFT async event");if(type==METransformNeedInput)need++;
            if(type==METransformHaveOutput){MFT_OUTPUT_DATA_BUFFER ob{};ComPtr<IMFSample> fallback;if(!(osi.dwFlags&MFT_OUTPUT_STREAM_PROVIDES_SAMPLES)&&!(osi.dwFlags&MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES)){ck(MFCreateSample(&fallback),"output sample");ComPtr<IMFMediaBuffer> b;ck(MFCreateMemoryBuffer(osi.cbSize,&b),"compressed output buffer");ck(fallback->AddBuffer(b.Get()),"add output buffer");ob.pSample=fallback.Get();}
                DWORD flags=0;HRESULT hr=enc->ProcessOutput(0,1,&ob,&flags);if(ob.pEvents){ob.pEvents->Release();ob.pEvents=nullptr;}if(hr==MF_E_TRANSFORM_STREAM_CHANGE){if(ob.pSample&&ob.pSample!=fallback.Get())ob.pSample->Release();ob.pSample=nullptr;ComPtr<IMFMediaType> revised;ck(enc->GetOutputAvailableType(0,0,&revised),"revised H264 output");ck(enc->SetOutputType(0,revised.Get(),0),"set revised H264 output");ck(enc->GetOutputStreamInfo(0,&osi),"revised output info");ev.Reset();continue;}if(FAILED(hr)){if(ob.pSample&&ob.pSample!=fallback.Get())ob.pSample->Release();ck(hr,"ProcessOutput");}ComPtr<IMFSample> result;if(ob.pSample==fallback.Get()){result=fallback;}else result.Attach(ob.pSample);if(result){DWORD size=0;ck(result->GetTotalLength(&size),"compressed size");bytes+=size;if(size>0){ComPtr<IMFMediaBuffer> compressed;ck(result->ConvertToContiguousBuffer(&compressed),"compressed buffer");BYTE* data=nullptr;DWORD max=0,len=0;ck(compressed->Lock(&data,&max,&len),"compressed bitstream lock");if(len>=4&&data[0]==0&&data[1]==0&&(data[2]==1||(data[2]==0&&data[3]==1)))annexb++;if(stream_mode){if(!write_au(data,len)){compressed->Unlock();throw std::runtime_error("compressed pipe closed or invalid AU");}std::fflush(stdout);}compressed->Unlock();encoded++;LONGLONG pts=0;ck(result->GetSampleTime(&pts),"encoded sample PTS");auto match=std::find_if(pending.begin(),pending.end(),[&](int idx){return slots[idx].pts==pts;});if(match==pending.end())throw std::runtime_error("encoder output PTS does not match a held GPU surface");int idx=*match;pending.erase(match);encdelay.push_back(us(slots[idx].stamp));slots[idx].busy=false;now=Clock::now();if(!first)gaps.push_back(std::chrono::duration_cast<std::chrono::microseconds>(now-last).count());last=now;first=false;}}}
            ev.Reset();}
        if(!pending.empty()&&us(slots[pending.front()].stamp)>1000000)throw std::runtime_error("native encode stalled");
        if(Clock::now()>=capture_until&&!draining){ck(enc->ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN,0),"drain tail");draining=true;}
        if(Clock::now()<capture_until&&need>0 && pending.size()<2){int i=slots[0].busy?1:0;DXGI_OUTDUPL_FRAME_INFO info{};ComPtr<IDXGIResource> resource;Grab g{dda.Get()};HRESULT hr=dda->AcquireNextFrame(0,&info,&resource);if(hr==S_OK){g.held=true;if(info.LastPresentTime.QuadPart!=0){changed++;auto stamp=Clock::now();ComPtr<ID3D11Texture2D> tex;ck(resource.As(&tex),"capture surface");ctx->CopyResource(bgra.Get(),tex.Get());D3D11_VIDEO_PROCESSOR_STREAM stream{};stream.Enable=TRUE;stream.pInputSurface=inview.Get();ck(vc->VideoProcessorBlt(vp.Get(),slots[i].view.Get(),0,1,&stream),"GPU VPP");ComPtr<IMFSample> sample;ck(MFCreateSample(&sample),"input sample");ComPtr<IMFMediaBuffer> buffer;ck(MFCreateDXGISurfaceBuffer(__uuidof(ID3D11Texture2D),slots[i].nv12.Get(),0,FALSE,&buffer),"GPU surface buffer");ck(sample->AddBuffer(buffer.Get()),"add GPU buffer");slots[i].pts=std::chrono::duration_cast<std::chrono::nanoseconds>(stamp-start).count()/100;ck(sample->SetSampleTime(slots[i].pts),"sample time");ck(sample->SetSampleDuration(10000000/fps),"duration");ck(enc->ProcessInput(0,sample.Get(),0),"ProcessInput");prep.push_back(us(stamp));slots[i].stamp=stamp;slots[i].busy=true;pending.push_back(i);need--;submitted++;}}else if(hr!=DXGI_ERROR_WAIT_TIMEOUT)ck(hr,"AcquireNextFrame");}
        Sleep(1);
    }
    enc->ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH,0);enc->ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING,0);
    std::fprintf(report,"NATIVE_GPU seconds=%d inputs=%d acquired=%d submitted=%d encoded=%d compressed_bytes=%lld pending=%zu annexb=%d\n",seconds,inputs,changed,submitted,encoded,bytes,pending.size(),annexb);quant("gpu_submit",prep);quant("acquire_to_encoded",encdelay);quant("encoded_gap",gaps);return encoded>0 && annexb==encoded && pending.empty()?0:2;
}
int main(int argc,char** argv){try{if(argc!=3&&argc!=4&&argc!=9)return 3;Config cfg;if(argc>=4){if(std::strcmp(argv[3],"--stream"))return 3;stream_mode=true;aud_mode=std::getenv("GDESK_NATIVE_AUD")!=nullptr;report=stderr;_setmode(_fileno(stdout),_O_BINARY);}if(argc==9){cfg.output=std::strtoul(argv[4],nullptr,10);cfg.w=std::strtoul(argv[5],nullptr,10);cfg.h=std::strtoul(argv[6],nullptr,10);cfg.fps=std::strtoul(argv[7],nullptr,10);cfg.rate=std::strtoul(argv[8],nullptr,10);}if(cfg.w<4||cfg.h<2||cfg.w>4096||cfg.h>4096||cfg.w%4||cfg.h%2||!cfg.fps||cfg.fps>120||!cfg.rate||cfg.rate>100)return 3;return run(std::strtoul(argv[1],nullptr,10),std::atoi(argv[2]),cfg);}catch(const std::exception& e){std::fprintf(stderr,"native probe: %s\n",e.what());return 1;}}








