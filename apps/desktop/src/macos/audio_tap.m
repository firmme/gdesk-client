#import <Foundation/Foundation.h>
#import <CoreAudio/CoreAudio.h>
#import <CoreAudio/AudioHardwareTapping.h>
#import <CoreAudio/CATapDescription.h>
#import <unistd.h>
#import <stdbool.h>
extern void gd_audio_tap_pcm(void *, const float *, const float *, size_t, double);
typedef struct { AudioObjectID tap, device; AudioDeviceIOProcID proc; void *context; double rate; bool started; } GDAudioTap;
static OSStatus gd_audio_io(AudioObjectID device, const AudioTimeStamp *now,
 const AudioBufferList *input, const AudioTimeStamp *inputTime,
 AudioBufferList *output, const AudioTimeStamp *outputTime, void *ref) {
    GDAudioTap *s=ref;
    if (!input || !input->mNumberBuffers) return noErr;
    const AudioBuffer *a=&input->mBuffers[0];
    if (a->mNumberChannels==2 && a->mData)
        gd_audio_tap_pcm(s->context,a->mData,NULL,a->mDataByteSize/(2*sizeof(float)),s->rate);
    else if(input->mNumberBuffers>=2 && a->mNumberChannels==1 && a->mData) {
        const AudioBuffer *b=&input->mBuffers[1];
        if(b->mNumberChannels==1 && b->mData)
            gd_audio_tap_pcm(s->context,a->mData,b->mData,MIN(a->mDataByteSize,b->mDataByteSize)/sizeof(float),s->rate);
    }
    return noErr;
}
void gd_audio_tap_stop(void *ref) {
    if (@available(macOS 14.2,*)) {
        GDAudioTap *s=ref;
        if(!s) return;
        if(s->started) AudioDeviceStop(s->device,s->proc);
        if(s->proc) AudioDeviceDestroyIOProcID(s->device,s->proc);
        if(s->device) AudioHardwareDestroyAggregateDevice(s->device);
        if(s->tap) AudioHardwareDestroyProcessTap(s->tap);
        free(s);
    }
}
bool gd_audio_tap_supported(void) { if (@available(macOS 14.2,*)) return true; return false; }
void *gd_audio_tap_start(void *ctx,bool both) {
    if (@available(macOS 14.2,*)) {
        @autoreleasepool {
            GDAudioTap *s=calloc(1,sizeof(*s)); if(!s) return NULL;
            s->context=ctx;
            pid_t pid=getpid(); AudioObjectID process=0; UInt32 size=sizeof(process);
            AudioObjectPropertyAddress translate={kAudioHardwarePropertyTranslatePIDToProcessObject,kAudioObjectPropertyScopeGlobal,kAudioObjectPropertyElementMain};
            AudioObjectGetPropertyData(kAudioObjectSystemObject,&translate,sizeof(pid),&pid,&size,&process);
            NSArray *excluded=process?@[@(process)]:@[];
            CATapDescription *desc=[[CATapDescription alloc] initStereoGlobalTapButExcludeProcesses:excluded];
            NSDictionary *spec=nil;
            desc.name=@"GDesk System Audio";
            desc.privateTap=YES;
            desc.muteBehavior=both?CATapUnmuted:CATapMutedWhenTapped;
            if(AudioHardwareCreateProcessTap(desc,&s->tap)!=noErr) goto failed;
            AudioStreamBasicDescription asbd={0};
            size=sizeof(asbd);
            AudioObjectPropertyAddress format={kAudioTapPropertyFormat,kAudioObjectPropertyScopeGlobal,kAudioObjectPropertyElementMain};
            if(AudioObjectGetPropertyData(s->tap,&format,0,NULL,&size,&asbd)!=noErr ||
               asbd.mFormatID!=kAudioFormatLinearPCM || !(asbd.mFormatFlags&kAudioFormatFlagIsFloat) ||
               asbd.mBitsPerChannel!=32 || asbd.mChannelsPerFrame!=2) goto failed;
            s->rate=asbd.mSampleRate;
            spec=@{
                @kAudioAggregateDeviceNameKey:@"GDesk Private Audio",
                @kAudioAggregateDeviceUIDKey:[[NSUUID UUID] UUIDString],
                @kAudioAggregateDeviceIsPrivateKey:@YES,
                @kAudioAggregateDeviceTapListKey:@[@{@kAudioSubTapUIDKey:desc.UUID.UUIDString,@kAudioSubTapDriftCompensationKey:@YES}],
                @kAudioAggregateDeviceTapAutoStartKey:@YES
            };
            if(AudioHardwareCreateAggregateDevice((__bridge CFDictionaryRef)spec,&s->device)!=noErr) goto failed;
            if(AudioDeviceCreateIOProcID(s->device,gd_audio_io,s,&s->proc)!=noErr) goto failed;
            if(AudioDeviceStart(s->device,s->proc)!=noErr) goto failed;
            s->started=true;
            return s;
        failed:
            gd_audio_tap_stop(s);
            return NULL;
        }
    }
    return NULL;
}
