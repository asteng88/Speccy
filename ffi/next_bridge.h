#pragma once
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct NextVm NextVm;

NextVm* next_vm_create(void);
void next_vm_destroy(NextVm* vm);

/// Loads a `.nex` file into a fresh ZX Spectrum Next machine and mounts `root_dir`
/// (typically the `.nex` file's parent directory) as the writable esxDOS host directory
/// so multi-file `.nex` games stream their assets with zero user setup.
/// Returns 1 on success, 0 on failure (check `next_vm_last_error`).
int next_vm_load_nex(NextVm* vm, const char* nex_path, const char* root_dir, int silent);

/// Returns a static/member C string describing the last error (empty if none).
const char* next_vm_last_error(const NextVm* vm);

/// Executes one full video frame (50 Hz PAL or 60 Hz depending on NextREG timing).
void next_vm_run_frame(NextVm* vm);

/// Releases all keys in the ZX keyboard matrix and extended key register.
void next_vm_release_all_keys(NextVm* vm);

/// Sets a classic 8x5 ZX Spectrum keyboard matrix key (row 0..7, col 0..4).
void next_vm_set_matrix_key(NextVm* vm, int row, int col, int pressed);

/// Sets a ZX Spectrum Next extended key (0..15, matching Keyboard::ExtKey).
void next_vm_set_extended_key(NextVm* vm, int ext_id, int pressed);

/// Sets Joy 0 (left connector / port 0x1F Kempston & Mega Drive) 12-bit input mask:
/// bit 0=R, 1=L, 2=D, 3=U, 4=B(Fire1), 5=C(Fire2), 6=A, 7=START.
void next_vm_set_joy_left(NextVm* vm, uint16_t bits12);

/// Returns pointer to canonical ARGB8888 framebuffer (`640 x 256`).
const uint32_t* next_vm_framebuffer(NextVm* vm, int* out_w, int* out_h);

/// Reads available stereo audio from jnext's Mixer and downmixes to mono float32 (-1..1).
/// Returns number of mono samples written.
int next_vm_read_audio_mono_f32(NextVm* vm, float* out_pcm, int max_samples);

/// Clears buffered audio samples in jnext's Mixer.
void next_vm_clear_audio(NextVm* vm);

/// Performs a soft reset.
void next_vm_soft_reset(NextVm* vm);

/// Returns current CPU speed code (0=3.5MHz, 1=7MHz, 2=14MHz, 3=28MHz).
uint8_t next_vm_cpu_speed_code(const NextVm* vm);

#ifdef __cplusplus
}
#endif
