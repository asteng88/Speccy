#pragma once

// Force-included for MSVC builds of untouched upstream `vendor/jnext` sources.
// Keeps `vendor/jnext` 100% pristine so upstream updates remain a clean `git pull`.
#ifdef _MSC_VER

#ifndef __builtin_expect
#define __builtin_expect(expr, val) (expr)
#endif

#ifndef __attribute__
#define __attribute__(x)
#endif

#ifdef __cplusplus
#include <cmath>
#endif

#ifndef NOMINMAX
#define NOMINMAX
#endif
#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif

// Pre-include Windows SDK headers while Win32 parameter macros (IN/OUT/DELETE)
// are still active for the SDK itself, then undefine colliding macros so jnext
// enums/constants (StepMode::OUT, ExtKey::DELETE, Renderer::TRANSPARENT,
// dbgkeys::MOD_SHIFT/MOD_ALT) compile cleanly on MSVC without touching vendor/jnext.
#include <winsock2.h>
#include <ws2tcpip.h>
#include <windows.h>
#include <winhttp.h>
#include <bcrypt.h>
#include <iphlpapi.h>

#ifdef OUT
#undef OUT
#endif
#ifdef IN
#undef IN
#endif
#ifdef DELETE
#undef DELETE
#endif
#ifdef ERROR
#undef ERROR
#endif
#ifdef TRANSPARENT
#undef TRANSPARENT
#endif
#ifdef OPAQUE
#undef OPAQUE
#endif
#ifdef MOD_SHIFT
#undef MOD_SHIFT
#endif
#ifdef MOD_ALT
#undef MOD_ALT
#endif
#ifdef MOD_CONTROL
#undef MOD_CONTROL
#endif
#ifdef MOD_WIN
#undef MOD_WIN
#endif
#ifdef min
#undef min
#endif
#ifdef max
#undef max
#endif
#ifdef near
#undef near
#endif

#endif // _MSC_VER
