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
