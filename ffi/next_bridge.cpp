#include "next_bridge.h"

#include "core/emulator.h"
#include "core/emulator_config.h"
#include "core/log.h"
#include "core/screenshot.h"
#include "input/joystick_dispatcher.h"
#if !defined(_WIN32)
#include "core/sdcard_provisioner.h"
#include "core/sha256_stream.h"
#include <filesystem>
#include <fstream>
#endif

#include <algorithm>
#include <cstring>
#include <memory>
#include <mutex>
#include <string>
#include <vector>

// Silence noisy spdlog stderr output by default when embedded inside the desktop app.
static std::once_flag g_log_init_once;
static void ensure_jnext_logging_quiet() {
    std::call_once(g_log_init_once, []() {
        Log::init();
        Log::parse_levels("err");
    });
}

// ---------------------------------------------------------------------------
// Minimal stubs for screenshot.h (we encode PNGs on the Rust side using `png`
// crate, avoiding any libpng C dependency) and JoystickDispatcher (we feed
// Joystick::set_joy_left() directly from Rust, avoiding any SDL3 dependency).
// ---------------------------------------------------------------------------
ScreenshotFormat screenshot_format_for_path(const std::string& path) {
    if (path.size() >= 4) {
        std::string ext = path.substr(path.size() - 4);
        for (char& c : ext) c = static_cast<char>(std::tolower(static_cast<unsigned char>(c)));
        if (ext == ".scr") return ScreenshotFormat::Scr;
    }
    return ScreenshotFormat::Png;
}

const char* screenshot_format_ext(ScreenshotFormat fmt) {
    return fmt == ScreenshotFormat::Scr ? ".scr" : ".png";
}

bool save_screenshot_png(const std::string&, const uint32_t*, int, int) { return false; }
bool encode_png(const uint32_t*, int, int, std::vector<uint8_t>& out) { out.clear(); return false; }
bool save_screenshot_scr(const std::string&, const std::vector<uint8_t>&) { return false; }
bool save_screenshot(const std::string&, const uint32_t*, int, int, const Ula&) { return false; }
std::string auto_timestamped_path(const std::string&, const std::string&, std::time_t) { return {}; }
std::string auto_screenshot_path(const std::string&, ScreenshotFormat, std::time_t) { return {}; }
std::string default_quick_screenshot_dir() { return {}; }

void JoystickDispatcher::set_cursor_bit(int, CursorBit, bool) {}

#if !defined(_WIN32)
// Zero-dependency POSIX (Linux/macOS) sdcard::* implementation using jnext's own
// portable Sha256Stream so embedded builds do not require libcurl or OpenSSL.
namespace sdcard {

bool http_download(const std::string&, const std::string&, const ProgressFn&,
                   std::string& err, const DownloadTimings&) {
    err = "SD-card HTTP download is disabled in embedded Speccy build";
    return false;
}

std::string transport_reason(long) {
    return "SD-card HTTP download is disabled in embedded Speccy build";
}

std::string sha256_hex(const std::vector<uint8_t>& bytes) {
    Sha256Stream s;
    s.update(bytes.data(), bytes.size());
    return s.final_hex();
}

std::string sha256_file(const std::string& path) {
    std::error_code ec;
    if (std::filesystem::is_directory(path, ec)) return {};
    std::ifstream f(path, std::ios::binary);
    if (!f) return {};
    Sha256Stream s;
    std::vector<uint8_t> buf(1 << 16);
    for (;;) {
        f.read(reinterpret_cast<char*>(buf.data()), static_cast<std::streamsize>(buf.size()));
        const std::streamsize n = f.gcount();
        if (n > 0) s.update(buf.data(), static_cast<size_t>(n));
        if (f.bad()) return {};
        if (f.eof()) break;
        if (f.fail()) return {};
    }
    return s.final_hex();
}

}  // namespace sdcard
#endif

// ---------------------------------------------------------------------------
// NextVm opaque wrapper around untouched jnext::Emulator
// ---------------------------------------------------------------------------
struct NextVm {
    std::unique_ptr<Emulator> emu;
    std::string last_error;
    std::string loaded_nex_path;
    std::string loaded_root_dir;
    bool loaded_silent = false;
    std::vector<int16_t> stereo_scratch;
};

extern "C" {

NextVm* next_vm_create(void) {
    ensure_jnext_logging_quiet();
    auto* vm = new NextVm();
    vm->stereo_scratch.reserve(4096);
    return vm;
}

void next_vm_destroy(NextVm* vm) {
    if (!vm) return;
    if (vm->emu) {
        vm->emu->finish_outputs();
        vm->emu.reset();
    }
    delete vm;
}

int next_vm_load_nex(NextVm* vm, const char* nex_path, const char* root_dir, int silent) {
    if (!vm || !nex_path || !nex_path[0]) {
        if (vm) vm->last_error = "Invalid .nex path";
        return 0;
    }
    ensure_jnext_logging_quiet();

    vm->last_error.clear();
    vm->loaded_nex_path = nex_path;
    vm->loaded_root_dir = (root_dir && root_dir[0]) ? std::string(root_dir) : std::string();
    vm->loaded_silent = (silent != 0);

    // Cold-construct a fresh Emulator so every launch starts with pristine FPGA state.
    if (vm->emu) {
        vm->emu->finish_outputs();
        vm->emu.reset();
    }
    vm->emu = std::make_unique<Emulator>();

    EmulatorConfig cfg;
    cfg.type = MachineType::ZXN_ISSUE2;
    cfg.turbo_sound = true;
    cfg.no_sdcard = true;
    cfg.esxdos_stub = true;
    if (!vm->loaded_root_dir.empty()) {
        cfg.esxdos_stub_root = vm->loaded_root_dir;
        cfg.esxdos_stub_writable = true;
    }
    cfg.allow_experimental_nex_v13 = true;
    cfg.silent = vm->loaded_silent;

    if (!vm->emu->init(cfg)) {
        vm->last_error = "jnext Emulator::init() failed";
        return 0;
    }
    if (!vm->emu->load_nex(vm->loaded_nex_path)) {
        vm->last_error = "jnext Emulator::load_nex() failed for " + vm->loaded_nex_path;
        return 0;
    }
    vm->emu->render_framebuffer_now();
    return 1;
}

const char* next_vm_last_error(const NextVm* vm) {
    if (!vm) return "null vm";
    return vm->last_error.c_str();
}

void next_vm_run_frame(NextVm* vm) {
    if (!vm || !vm->emu) return;
    vm->emu->run_frame();
    // Handle sibling-NEX chaining (e.g. launcher.nex -> game.nex via esxDOS) seamlessly!
    std::string chain_nex = vm->emu->take_nex_load_request();
    if (!chain_nex.empty()) {
        vm->emu->load_nex(chain_nex);
    }
    if (vm->emu->take_hard_reset_request()) {
        next_vm_load_nex(
            vm,
            vm->loaded_nex_path.c_str(),
            vm->loaded_root_dir.c_str(),
            vm->loaded_silent ? 1 : 0);
    }
}

void next_vm_release_all_keys(NextVm* vm) {
    if (!vm || !vm->emu) return;
    vm->emu->keyboard().release_all_keys();
}

void next_vm_set_matrix_key(NextVm* vm, int row, int col, int pressed) {
    if (!vm || !vm->emu) return;
    vm->emu->keyboard().set_matrix_bit(row, col, pressed != 0);
}

void next_vm_set_extended_key(NextVm* vm, int ext_id, int pressed) {
    if (!vm || !vm->emu) return;
    vm->emu->keyboard().set_extended_key(ext_id, pressed != 0);
}

void next_vm_set_joy_left(NextVm* vm, uint16_t bits12) {
    if (!vm || !vm->emu) return;
    vm->emu->joystick().set_joy_left(bits12);
}

const uint32_t* next_vm_framebuffer(NextVm* vm, int* out_w, int* out_h) {
    if (!vm || !vm->emu) {
        if (out_w) *out_w = 0;
        if (out_h) *out_h = 0;
        return nullptr;
    }
    if (out_w) *out_w = vm->emu->get_framebuffer_width();
    if (out_h) *out_h = vm->emu->get_framebuffer_height();
    return vm->emu->get_framebuffer();
}

int next_vm_read_audio_mono_f32(NextVm* vm, float* out_pcm, int max_samples) {
    if (!vm || !vm->emu || !out_pcm || max_samples <= 0) return 0;
    Mixer& mixer = vm->emu->mixer();
    int avail = mixer.available();
    if (avail <= 0) return 0;
    int to_read = std::min(avail, max_samples);
    vm->stereo_scratch.resize(static_cast<size_t>(to_read) * 2);
    int got = mixer.read_samples(vm->stereo_scratch.data(), to_read);
    constexpr float kScale = 1.0f / 65536.0f; // (L + R) / (2 * 32768)
    for (int i = 0; i < got; ++i) {
        int32_t sum = static_cast<int32_t>(vm->stereo_scratch[i * 2]) +
                      static_cast<int32_t>(vm->stereo_scratch[i * 2 + 1]);
        out_pcm[i] = std::clamp(static_cast<float>(sum) * kScale, -1.0f, 1.0f);
    }
    return got;
}

void next_vm_clear_audio(NextVm* vm) {
    if (!vm || !vm->emu) return;
    vm->emu->mixer().reset();
}

void next_vm_soft_reset(NextVm* vm) {
    if (!vm || !vm->emu) return;
    vm->emu->soft_reset();
}

uint8_t next_vm_cpu_speed_code(const NextVm* vm) {
    if (!vm || !vm->emu) return 0;
    return vm->emu->nextreg().read(0x07) & 0x03;
}

} // extern "C"
