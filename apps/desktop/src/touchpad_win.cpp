#ifndef WINVER
#define WINVER 0x0A00
#endif
#ifndef _WIN32_WINNT
#define _WIN32_WINNT 0x0A00
#endif
#include <windows.h>
#include <commctrl.h>
#include <directmanipulation.h>
#include <cmath>
#include <new>

namespace {
constexpr UINT_PTR kSubclass = 0x47445054; // GDPT
constexpr UINT_PTR kTimer = kSubclass;
constexpr UINT_PTR kPasteSubclass = 0x47445043; // GDPC

bool paste_chord(UINT key, bool ctrl, bool shift, bool alt, bool win) {
    return !alt && !win && ((key == 'V' && ctrl && !shift) ||
                            (key == VK_INSERT && shift && !ctrl));
}

// Independent of DirectManipulation and limited to this viewer HWND.
// Winit consumes the paste key-down even when no text payload is available.
struct ClipboardInput {
    bool allowed = false;
    bool swallowed_v = false, swallowed_insert = false, swallowed_delete = false;
    unsigned events = 0;
    unsigned char commands[16]{};
    unsigned count = 0;
    bool enqueue(unsigned char command, HWND hwnd) {
        if (count == sizeof(commands)) return false;
        commands[count++] = command;
        InvalidateRect(hwnd, nullptr, FALSE);
        return true;
    }
};
LRESULT CALLBACK paste_route(HWND hwnd, UINT msg, WPARAM wparam, LPARAM lparam,
                            UINT_PTR id, DWORD_PTR data) {
    auto* input = reinterpret_cast<ClipboardInput*>(data);
    switch (msg) {
    case WM_KEYDOWN: {
        bool* swallowed = wparam == 'V' ? &input->swallowed_v :
                         wparam == VK_INSERT ? &input->swallowed_insert :
                         wparam == VK_DELETE ? &input->swallowed_delete : nullptr;
        if (swallowed && *swallowed) return 0;
        if (swallowed && !(lparam & (1LL << 30))) {
            auto down = [](int key) { return GetKeyState(key) < 0; };
            const bool ctrl = down(VK_CONTROL), shift = down(VK_SHIFT);
            unsigned char command = 0;
            if (!down(VK_MENU) && !down(VK_LWIN) && !down(VK_RWIN)) {
                if (wparam == 'V' && ctrl && !shift) command = 1;
                if (wparam == VK_INSERT && shift && !ctrl) command = 2;
                if (wparam == VK_INSERT && ctrl && !shift) command = 4;
                if (wparam == VK_DELETE && shift && !ctrl) command = 5;
            }
            if (command) {
                // Only paste combinations enter paste-only diagnostic counters.
                if (command <= 2) input->events |= 0x10;
                if (input->allowed && GetFocus() == hwnd && input->enqueue(command, hwnd)) {
                    *swallowed = true;
                    if (command <= 2) input->events |= command == 2 ? 0x400 : 0x800;
                    return 0;
                }
                if (command <= 2) input->events |= 0x80;
            }
        }
        break;
    }
    case WM_PASTE:
    case WM_APPCOMMAND:
        if (msg == WM_PASTE || GET_APPCOMMAND_LPARAM(lparam) == APPCOMMAND_PASTE) {
            input->events |= msg == WM_PASTE ? 0x100 : 0x200;
            if (input->allowed && GetFocus() == hwnd && input->enqueue(3, hwnd)) {
                return msg == WM_PASTE ? 0 : TRUE;
            }
            input->events |= 0x80;
        }
        break;
    case WM_KEYUP: {
        bool* swallowed = wparam == 'V' ? &input->swallowed_v :
                         wparam == VK_INSERT ? &input->swallowed_insert :
                         wparam == VK_DELETE ? &input->swallowed_delete : nullptr;
        if (swallowed && *swallowed) {
            *swallowed = false;
            input->events |= 0x20;
            return 0;
        }
        break;
    }
    case WM_KILLFOCUS:
        if (input->count) input->events |= 0x40;
        input->allowed = false;
        input->count = 0;
        input->swallowed_v = input->swallowed_insert = input->swallowed_delete = false;
        break;
    case WM_NCDESTROY:
        RemoveWindowSubclass(hwnd, paste_route, id);
        input->~ClipboardInput();
        HeapFree(GetProcessHeap(), 0, input);
        break;
    }
    return DefSubclassProc(hwnd, msg, wparam, lparam);
}
enum class Intent { Pending, Scroll, Pinch };

struct Touchpad {
    HWND hwnd;
    IDirectManipulationManager* manager = nullptr;
    IDirectManipulationViewport* viewport = nullptr;
    IDirectManipulationUpdateManager* updater = nullptr;
    IDirectManipulationContent* content = nullptr;
    RECT area{};
    RECT bounds{};
    bool com = false, activated = false, allowed = false, tracking = false;
    bool ready = false, running = false;
    unsigned idle = 0;
    Intent intent = Intent::Pending;
    float scale = 1.f, x = 0.f, y = 0.f;
    float zoom = 1.f, dx = 0.f, dy = 0.f;

    explicit Touchpad(HWND window) : hwnd(window) {}
    ~Touchpad() {
        end();
        if (viewport) viewport->Abandon();
        if (activated) manager->Deactivate(hwnd);
        if (content) content->Release();
        if (viewport) viewport->Release();
        if (updater) updater->Release();
        if (manager) manager->Release();
        if (com) CoUninitialize();
    }
    bool init() {
        const HRESULT hr = CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED);
        com = SUCCEEDED(hr);
        if (!com && hr != RPC_E_CHANGED_MODE) return false;
        if (FAILED(CoCreateInstance(__uuidof(DirectManipulationManager), nullptr,
                CLSCTX_INPROC_SERVER, IID_PPV_ARGS(&manager))) ||
            FAILED(manager->GetUpdateManager(IID_PPV_ARGS(&updater))) ||
            FAILED(manager->CreateViewport(nullptr, hwnd, IID_PPV_ARGS(&viewport)))) return false;
        const auto config = static_cast<DIRECTMANIPULATION_CONFIGURATION>(
            DIRECTMANIPULATION_CONFIGURATION_INTERACTION |
            DIRECTMANIPULATION_CONFIGURATION_TRANSLATION_X |
            DIRECTMANIPULATION_CONFIGURATION_TRANSLATION_Y |
            DIRECTMANIPULATION_CONFIGURATION_TRANSLATION_INERTIA |
            DIRECTMANIPULATION_CONFIGURATION_RAILS_X |
            DIRECTMANIPULATION_CONFIGURATION_RAILS_Y |
            DIRECTMANIPULATION_CONFIGURATION_SCALING);
        if (!GetClientRect(hwnd, &bounds) || bounds.right <= 0 || bounds.bottom <= 0 ||
            FAILED(viewport->ActivateConfiguration(config)) ||
            FAILED(viewport->SetViewportOptions(DIRECTMANIPULATION_VIEWPORT_OPTIONS_MANUALUPDATE)) ||
            FAILED(viewport->SetViewportRect(&bounds)) ||
            FAILED(viewport->GetPrimaryContent(IID_PPV_ARGS(&content))) ||
            FAILED(manager->Activate(hwnd))) return false;
        activated = true;
        return SUCCEEDED(viewport->Enable());
    }
    void end() {
        if (!tracking) return;
        tracking = false;
        KillTimer(hwnd, kTimer);
    }
    void cancel() {
        allowed = false;
        zoom = 1.f;
        dx = dy = 0.f;
        if (tracking) {
            end();
            viewport->Stop();
        }
    }
    bool hit(UINT32 id) {
        POINTER_INPUT_TYPE type{};
        POINT pt{};
        if (!allowed || GetFocus() != hwnd || !GetPointerType(id, &type) ||
            type != PT_TOUCHPAD || !GetCursorPos(&pt) || !ScreenToClient(hwnd, &pt) ||
            !PtInRect(&area, pt)) return false;
        DIRECTMANIPULATION_STATUS status{};
        if (SUCCEEDED(viewport->GetStatus(&status)) &&
            (!tracking || status == DIRECTMANIPULATION_INERTIA)) {
            // Reset only the virtual transform. A fresh gesture can interrupt inertia.
            if (status == DIRECTMANIPULATION_INERTIA) viewport->Stop();
            RECT rect{};
            if (GetClientRect(hwnd, &rect) && rect.right > 0 && rect.bottom > 0 &&
                !EqualRect(&rect, &bounds) && SUCCEEDED(viewport->SetViewportRect(&rect))) {
                bounds = rect;
            }
            viewport->ZoomToRect(0.f, 0.f, static_cast<float>(bounds.right),
                                 static_cast<float>(bounds.bottom), FALSE);
            updater->Update(nullptr);
            float m[6]{};
            if (SUCCEEDED(content->GetContentTransform(m, 6)) && m[0] > 0.f) {
                scale = m[0]; x = m[4]; y = m[5];
            } else {
                scale = 1.f; x = y = 0.f;
            }
            intent = Intent::Pending;
            running = false;
        }
        if (!tracking && !SetTimer(hwnd, kTimer, 10, nullptr)) return false;
        tracking = true;
        idle = 0;
        if (SUCCEEDED(viewport->SetContact(id))) return true;
        if (!running) end();
        return false;
    }
    void tick() {
        if (!allowed || GetFocus() != hwnd) { cancel(); return; }
        updater->Update(nullptr);
        DIRECTMANIPULATION_STATUS status{};
        if (FAILED(viewport->GetStatus(&status))) { cancel(); return; }
        const bool moving = status == DIRECTMANIPULATION_RUNNING ||
                            status == DIRECTMANIPULATION_INERTIA;
        if (moving || running) {
            float m[6]{};
            if (SUCCEEDED(content->GetContentTransform(m, 6)) &&
                std::isfinite(m[0]) && m[0] > 0.f &&
                std::isfinite(m[4]) && std::isfinite(m[5])) {
                const float z = m[0] / scale, sx = m[4] - x, sy = m[5] - y;
                if (intent == Intent::Pending) {
                    if (std::abs(std::log(z)) >= 0.008f) intent = Intent::Pinch;
                    else if (std::hypot(sx, sy) >= 4.f) intent = Intent::Scroll;
                }
                if (intent != Intent::Pending) {
                    if (intent == Intent::Pinch) zoom *= z;
                    else { dx += sx; dy += sy; }
                    scale = m[0]; x = m[4]; y = m[5];
                    if (z != 1.f || sx != 0.f || sy != 0.f)
                        InvalidateRect(hwnd, nullptr, FALSE);
                }
            }
        }
        if (!moving && (running || ++idle >= 35)) end();
        running = moving;
    }
};

void destroy_touchpad(Touchpad* touchpad) {
    touchpad->~Touchpad();
    HeapFree(GetProcessHeap(), 0, touchpad);
}

LRESULT CALLBACK route(HWND hwnd, UINT message, WPARAM wparam, LPARAM lparam,
                       UINT_PTR id, DWORD_PTR data) {
    auto* touchpad = reinterpret_cast<Touchpad*>(data);
    switch (message) {
    case DM_POINTERHITTEST:
        if (touchpad->hit(LOWORD(wparam))) return 0;
        break;
    case WM_TIMER:
        if (wparam == kTimer) {
            if (touchpad->tracking) touchpad->tick();
            return 0;
        }
        break;
    case WM_KILLFOCUS:
        touchpad->cancel();
        break;
    case WM_NCDESTROY:
        RemoveWindowSubclass(hwnd, route, id);
        destroy_touchpad(touchpad);
        break;
    }
    return DefSubclassProc(hwnd, message, wparam, lparam);
}
}

extern "C" bool gdesk_paste_chord(UINT key, bool ctrl, bool shift, bool alt, bool win) {
    return paste_chord(key, ctrl, shift, alt, win);
}

// Low four bits are attachment state; other bits are paste-only diagnostics.
// No key text, handle, clipboard contents or other keyboard events leave this window.
extern "C" UINT gdesk_paste_take(HWND hwnd, bool allowed, unsigned char* commands, UINT capacity) {
    DWORD_PTR data = 0;
    if (!GetWindowSubclass(hwnd, paste_route, kPasteSubclass, &data)) {
        if (!allowed) return 0;
        void* storage = HeapAlloc(GetProcessHeap(), 0, sizeof(ClipboardInput));
        if (!storage) return 8;
        auto* input = new (storage) ClipboardInput();
        if (!SetWindowSubclass(hwnd, paste_route, kPasteSubclass,
                              reinterpret_cast<DWORD_PTR>(input))) {
            input->~ClipboardInput();
            HeapFree(GetProcessHeap(), 0, input);
            return 8;
        }
        data = reinterpret_cast<DWORD_PTR>(input);
    }
    auto* input = reinterpret_cast<ClipboardInput*>(data);
    input->allowed = allowed && GetFocus() == hwnd;
    const bool pending = input->allowed && input->count != 0;
    if (pending) {
        const unsigned count = input->count < capacity ? input->count : capacity;
        for (unsigned i = 0; i < count; ++i) commands[i] = input->commands[i];
    }
    const UINT state = 1 | (input->allowed ? 2 : 0) | (pending ? 4 : 0);
    const UINT result = state | input->events;
    input->count = 0;
    input->events = 0;
    return result;
}

extern "C" bool gdesk_touchpad_take(HWND hwnd, const RECT* area, bool allowed,
                                    float* zoom, float* x, float* y) {
    DWORD_PTR data = 0;
    if (!GetWindowSubclass(hwnd, route, kSubclass, &data)) {
        if (!allowed) return false;
        void* storage = HeapAlloc(GetProcessHeap(), 0, sizeof(Touchpad));
        if (!storage) return false;
        auto* p = new (storage) Touchpad(hwnd);
        if (!p->init()) {
            destroy_touchpad(p);
            return false;
        }
        p->ready = true;
        if (!SetWindowSubclass(hwnd, route, kSubclass,
                                             reinterpret_cast<DWORD_PTR>(p))) {
            destroy_touchpad(p);
            return false;
        }
        data = reinterpret_cast<DWORD_PTR>(p);
    }
    auto* p = reinterpret_cast<Touchpad*>(data);
    if (!p->ready || !allowed) { p->cancel(); return false; }
    p->area = *area;
    p->allowed = true;
    *zoom = p->zoom; *x = p->dx; *y = p->dy;
    p->zoom = 1.f; p->dx = p->dy = 0.f;
    return true;
}
