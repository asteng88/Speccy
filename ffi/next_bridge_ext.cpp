#include "next_bridge.h"

#include "core/emulator.h"
#include "core/emulator_config.h"
#include "core/log.h"

#include <cstring>
#include <memory>
#include <mutex>
#include <string>
#include <vector>

static std::once_flag g_ext_log_off_once;
static void silence_jnext_logs() {
    std::call_once(g_ext_log_off_once, []() {
        Log::init();
        // Silence false-positive "--no-sdcard has no ROM" errors since we seed
        // the bundled Sinclair 48K ROM directly into Next SRAM pages 0..7.
        Log::parse_levels("off");
    });
}

// Matches struct NextVm layout in ffi/next_bridge.cpp exactly.
struct NextVm {
    std::unique_ptr<Emulator> emu;
    std::string last_error;
    std::string loaded_nex_path;
    std::string loaded_root_dir;
    bool loaded_silent = false;
    std::vector<int16_t> stereo_scratch;
};

static void seed_48k_rom_into_next_sram(Emulator& emu, const uint8_t* rom48, size_t rom48_len) {
    if (!rom48 || rom48_len < 0x4000) return;
    // In ZXN_ISSUE2 mode (rom_in_sram_=true), SRAM pages 0..7 hold the 4 x 16KB ROM banks,
    // while user RAM banks 0..223 live at SRAM pages 0x20+. Mirroring the bundled 48K ROM
    // into all 4 ROM bank pairs matches jnext's direct --load behavior (emulator.cpp:7325)
    // so IM1 (0x0038), the 48K font (0x3D00), and ROM routines work with zero SD card setup.
    for (int bank = 0; bank < 4; ++bank) {
        uint8_t* p0 = emu.ram().page_ptr(static_cast<uint16_t>(bank * 2));
        uint8_t* p1 = emu.ram().page_ptr(static_cast<uint16_t>(bank * 2 + 1));
        if (p0) std::memcpy(p0, rom48, 0x2000);
        if (p1) std::memcpy(p1, rom48 + 0x2000, 0x2000);
    }
}

extern "C" {

int next_vm_load_nex_with_rom(
    NextVm* vm,
    const char* nex_path,
    const char* root_dir,
    int silent,
    const uint8_t* rom48,
    size_t rom48_len
) {
    if (!vm || !nex_path || !nex_path[0]) {
        if (vm) vm->last_error = "Invalid .nex path";
        return 0;
    }
    silence_jnext_logs();

    vm->last_error.clear();
    vm->loaded_nex_path = nex_path;
    vm->loaded_root_dir = (root_dir && root_dir[0]) ? std::string(root_dir) : std::string();
    vm->loaded_silent = (silent != 0);

    if (vm->emu) {
        vm->emu->finish_outputs();
        vm->emu.reset();
    }
    vm->emu = std::make_unique<Emulator>();

    EmulatorConfig cfg;
    cfg.type = MachineType::ZXN_ISSUE2;
    cfg.turbo_sound = true;
    cfg.no_sdcard = true;
    cfg.load_file = vm->loaded_nex_path;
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
    seed_48k_rom_into_next_sram(*vm->emu, rom48, rom48_len);
    // Match standard NextZXOS config.ini audio defaults (TurboSound + DAC + ABC stereo
    // + internal speaker enabled) so .nex games relying on firmware defaults get full audio.
    {
        auto& nr = vm->emu->nextreg();
        uint8_t nr08 = nr.read(0x08);
        nr.write(0x08, static_cast<uint8_t>(nr08 | 0x3A)); // b5=ABC stereo, b4=speaker, b3=DAC, b1=TurboSound
    }
    // Do NOT call render_framebuffer_now() before start_frame() — its palette
    // replay_init() would overwrite the post-firmware Layer 2 & Sprite palettes
    // with uninitialized baseline zeros before frame 1 runs.
    vm->emu->palette().start_frame();
    return 1;
}

} // extern "C"
