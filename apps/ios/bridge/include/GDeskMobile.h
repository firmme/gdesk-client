#ifndef GDESK_MOBILE_H
#define GDESK_MOBILE_H
#include <stdint.h>
#include <stddef.h>
#ifdef __cplusplus
extern "C" {
#endif

/* v1. All strings are counted UTF-8, not NUL terminated. Network callbacks
 * run serially on the handle's worker. Copy borrowed bytes before returning.
 * Do not perform blocking display/UI work in a callback. ctx must stay valid
 * until destroy returns. Commands/stop are safe from a callback; destroy is not. */
typedef void (*GDeskEventFn)(void *ctx, uint64_t handle, uint64_t mediaGeneration,
    const uint8_t *event, size_t eventLen, const uint8_t *bytes, size_t bytesLen);
uint32_t gdesk_ios_abi_version(void);
/* Generates no events; provide the installation's Keychain-backed 32-byte
 * device identity and the UTF-8 label "iPhone" or "iPad". Returns 0 on error. */
uint64_t gdesk_ios_create(const uint8_t *seed, size_t seedLen,
    const uint8_t *device, size_t deviceLen, GDeskEventFn callback, void *ctx);
/* 0 success, -1 invalid arguments, -2 unknown/stopped handle, -3 busy/full,
 * -4 worker error, -5 called from its own callback. Only start once. */
int32_t gdesk_ios_start(uint64_t handle);
int32_t gdesk_ios_send(uint64_t handle, const uint8_t *command, size_t length);
/* Explicit foreground clipboard request: 0=fetch to private cache directory,
 * 1=UTF-8 text, 2=PNG, 32=JSON [[safe-name,app-staged-file],...].
 * clip-cancel cancels bulk work. The session reports progress/status. */
int32_t gdesk_ios_clipboard(uint64_t handle, int32_t kind, const uint8_t *bytes, size_t length);
/* stop is asynchronous; a successfully started handle emits "closed" exactly
 * once. Call destroy off the main thread to stop and join; no later callback. */
int32_t gdesk_ios_stop(uint64_t handle);
int32_t gdesk_ios_destroy(uint64_t handle);
#ifdef __cplusplus
}
#endif
#endif
