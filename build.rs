use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn collect_cpp_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut items: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    items.sort();
    for path in items {
        if path.is_dir() {
            collect_cpp_files(&path, out);
        } else if path
            .extension()
            .and_then(|s| s.to_str())
            .map(|s| s.eq_ignore_ascii_case("cpp"))
            .unwrap_or(false)
        {
            out.push(path);
        }
    }
}

fn generate_version_h(jnext_root: &Path, out_dir: &Path) {
    let yaml_path = jnext_root.join("version.yaml");
    println!("cargo:rerun-if-changed={}", yaml_path.display());
    let yaml = fs::read_to_string(&yaml_path).unwrap_or_else(|_| "version: 1.0.0".to_string());
    let mut major = "1";
    let mut minor = "0";
    let mut patch = "0";
    for line in yaml.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("version:") {
            let v = rest.trim().trim_matches('"').trim_matches('\'');
            let parts: Vec<&str> = v.split('.').collect();
            if parts.len() >= 3 {
                major = parts[0];
                minor = parts[1];
                patch = parts[2];
                break;
            }
        }
    }
    let content = format!(
        "#pragma once\n\
         #define JNEXT_VERSION_MAJOR {major}\n\
         #define JNEXT_VERSION_MINOR {minor}\n\
         #define JNEXT_VERSION_PATCH {patch}\n\
         #define JNEXT_VERSION_STRING \"{major}.{minor}.{patch}\"\n"
    );
    fs::write(out_dir.join("version.h"), content).expect("write version.h");
}

fn generate_nextboot_rom_c(jnext_root: &Path, out_dir: &Path) -> PathBuf {
    let rom_path = jnext_root.join("roms").join("nextboot.rom");
    println!("cargo:rerun-if-changed={}", rom_path.display());
    let bytes = fs::read(&rom_path).expect("read vendor/jnext/roms/nextboot.rom");
    let mut src = String::with_capacity(bytes.len() * 6 + 256);
    src.push_str("#include <stdint.h>\n");
    src.push_str("const uint8_t nextboot_rom_data[] = {\n");
    for (i, b) in bytes.iter().enumerate() {
        if i % 16 == 0 {
            src.push_str("  ");
        }
        src.push_str(&format!("0x{b:02X},"));
        if i % 16 == 15 || i + 1 == bytes.len() {
            src.push('\n');
        }
    }
    src.push_str("};\n");
    src.push_str(&format!("const unsigned nextboot_rom_size = {};\n", bytes.len()));
    let out_c = out_dir.join("nextboot_rom.c");
    fs::write(&out_c, src).expect("write nextboot_rom.c");
    out_c
}

fn should_exclude_cpp(path: &Path, is_windows: bool) -> bool {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    // Skip files with external libpng / SDL3 / OpenSSL dependencies (we provide minimal stubs in next_bridge.cpp)
    if matches!(
        name.as_str(),
        "screenshot.cpp"
            | "gamepad_host.cpp"
            | "joystick_dispatcher.cpp"
            | "mouse_dispatcher.cpp"
            | "nextpi_provisioner.cpp"
    ) {
        return true;
    }
    // Skip platform-specific files that require external libcurl / Emscripten / Win32 APIs.
    // On non-Windows we provide zero-dependency sdcard::* stubs using jnext's sha256_stream.h in next_bridge.cpp.
    if name.ends_with("_curl.cpp") || name.ends_with("_web.cpp") {
        return true;
    }
    if is_windows {
        if name.ends_with("_posix.cpp") {
            return true;
        }
    } else if name.ends_with("_win.cpp") {
        return true;
    }
    false
}

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let jnext = manifest_dir.join("vendor").join("jnext");
    let ffi_dir = manifest_dir.join("ffi");
    let is_windows = env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows");
    let is_msvc = env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");

    println!("cargo:rerun-if-changed=ffi/next_bridge.h");
    println!("cargo:rerun-if-changed=ffi/next_bridge.cpp");
    println!("cargo:rerun-if-changed=ffi/next_bridge_ext.cpp");
    println!("cargo:rerun-if-changed=ffi/msvc_compat.h");
    println!("cargo:rerun-if-changed=ffi/shim_include/SDL3/SDL.h");
    println!("cargo:rerun-if-changed=build.rs");

    generate_version_h(&jnext, &out_dir);
    let nextboot_c = generate_nextboot_rom_c(&jnext, &out_dir);

    let zlib_include = env::var("DEP_Z_INCLUDE")
        .map(PathBuf::from)
        .expect("libz-sys must export DEP_Z_INCLUDE");

    let lib_file = |name: &str| {
        if is_msvc {
            out_dir.join(format!("{name}.lib"))
        } else {
            out_dir.join(format!("lib{name}.a"))
        }
    };

    // 1. Compile FUSE Z80 core with CORETEST defined (scoped to fuse_z80_core.c only, matching jnext CMake!)
    if lib_file("jnext_fuse_z80").is_file() {
        println!("cargo:rustc-link-search=native={}", out_dir.display());
        println!("cargo:rustc-link-lib=static=jnext_fuse_z80");
    } else {
        let mut fuse_build = cc::Build::new();
        fuse_build
            .file(jnext.join("third_party/fuse-z80/fuse_z80_core.c"))
            .include(jnext.join("third_party/fuse-z80"))
            .include(jnext.join("src"))
            .define("CORETEST", None)
            .warnings(false);
        if is_msvc {
            fuse_build.flag("/utf-8").define("_CRT_SECURE_NO_WARNINGS", None);
        }
        fuse_build.compile("jnext_fuse_z80");
    }

    // 2. Compile remaining C modules (FatFs, ZOT TZX, generated nextboot_rom.c)
    if lib_file("jnext_c_deps").is_file() {
        println!("cargo:rustc-link-search=native={}", out_dir.display());
        println!("cargo:rustc-link-lib=static=jnext_c_deps");
    } else {
        let mut c_build = cc::Build::new();
        c_build
            .file(jnext.join("third_party/fatfs/ff.c"))
            .file(jnext.join("third_party/fatfs/ffunicode.c"))
            .file(jnext.join("third_party/zot/tzx.c"))
            .file(&nextboot_c)
            .include(jnext.join("third_party/fatfs"))
            .include(jnext.join("third_party/zot"))
            .include(&jnext)
            .warnings(false);
        if is_msvc {
            c_build.flag("/utf-8").define("_CRT_SECURE_NO_WARNINGS", None);
        }
        c_build.compile("jnext_c_deps");
    }

    // 3. Compile untouched jnext headless C++17 core + base bridge (cached when already built in OUT_DIR)
    if lib_file("jnext_bridge").is_file() {
        println!("cargo:rustc-link-search=native={}", out_dir.display());
        println!("cargo:rustc-link-lib=static=jnext_bridge");
    } else {
        let subdirs = [
            "src/core",
            "src/cpu",
            "src/memory",
            "src/video",
            "src/audio",
            "src/port",
            "src/peripheral",
            "src/input",
            "src/debug",
            "src/profiler",
            "src/save",
            "src/esp01/src",
        ];
        let mut cpp_files = Vec::new();
        for sd in &subdirs {
            collect_cpp_files(&jnext.join(sd), &mut cpp_files);
        }
        cpp_files.retain(|p| !should_exclude_cpp(p, is_windows));
        cpp_files.push(ffi_dir.join("next_bridge.cpp"));

        let mut cxx_build = cc::Build::new();
        cxx_build
            .cpp(true)
            .files(&cpp_files)
            .include(jnext.join("src"))
            .include(&jnext)
            .include(jnext.join("third_party/spdlog/include"))
            .include(jnext.join("third_party/fuse-z80"))
            .include(jnext.join("third_party/zot"))
            .include(jnext.join("src/esp01/include"))
            .include(&out_dir)
            .include(&zlib_include)
            .include(ffi_dir.join("shim_include"))
            .include(&ffi_dir)
            .warnings(false);

        if is_msvc {
            let compat_h = ffi_dir.join("msvc_compat.h");
            cxx_build
                .flag("/std:c++17")
                .flag("/EHsc")
                .flag("/utf-8")
                .flag("/bigobj")
                .flag(format!("/FI{}", compat_h.display()))
                .define("NOMINMAX", None)
                .define("WIN32_LEAN_AND_MEAN", None)
                .define("_CRT_SECURE_NO_WARNINGS", None)
                .define("_WIN32_WINNT", Some("0x0601"))
                .define("WINVER", Some("0x0601"));
        } else {
            cxx_build.flag("-std=c++17");
        }

        cxx_build.compile("jnext_bridge");
    }

    // 4. Fast-rebuilding extension bridge (~1s) for ROM seeding & extra helpers
    let mut ext_build = cc::Build::new();
    ext_build
        .cpp(true)
        .file(ffi_dir.join("next_bridge_ext.cpp"))
        .include(jnext.join("src"))
        .include(&jnext)
        .include(jnext.join("third_party/spdlog/include"))
        .include(jnext.join("third_party/fuse-z80"))
        .include(jnext.join("third_party/zot"))
        .include(jnext.join("src/esp01/include"))
        .include(&out_dir)
        .include(&zlib_include)
        .include(ffi_dir.join("shim_include"))
        .include(&ffi_dir)
        .warnings(false);
    if is_msvc {
        let compat_h = ffi_dir.join("msvc_compat.h");
        ext_build
            .flag("/std:c++17")
            .flag("/EHsc")
            .flag("/utf-8")
            .flag("/bigobj")
            .flag(format!("/FI{}", compat_h.display()))
            .define("NOMINMAX", None)
            .define("WIN32_LEAN_AND_MEAN", None)
            .define("_CRT_SECURE_NO_WARNINGS", None)
            .define("_WIN32_WINNT", Some("0x0601"))
            .define("WINVER", Some("0x0601"));
    } else {
        ext_build.flag("-std=c++17");
    }
    ext_build.compile("jnext_bridge_ext");

    if is_windows {
        println!("cargo:rustc-link-lib=winhttp");
        println!("cargo:rustc-link-lib=bcrypt");
        println!("cargo:rustc-link-lib=ws2_32");
        println!("cargo:rustc-link-lib=iphlpapi");
        embed_windows_app_icon(&manifest_dir, &out_dir);
    }
}

fn find_windows_rc_exe() -> Option<PathBuf> {
    if std::process::Command::new("rc.exe")
        .arg("/?")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok()
    {
        return Some(PathBuf::from("rc.exe"));
    }
    let kits_bin = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    if let Ok(entries) = fs::read_dir(kits_bin) {
        let mut versions: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path().join("x64").join("rc.exe"))
            .filter(|p| p.is_file())
            .collect();
        versions.sort();
        if let Some(newest) = versions.pop() {
            return Some(newest);
        }
    }
    None
}

fn embed_windows_app_icon(manifest_dir: &Path, out_dir: &Path) {
    let rc_path = manifest_dir.join("assets").join("icons").join("app.rc");
    let ico_path = manifest_dir.join("assets").join("icons").join("app.ico");
    println!("cargo:rerun-if-changed={}", rc_path.display());
    println!("cargo:rerun-if-changed={}", ico_path.display());
    if !rc_path.is_file() || !ico_path.is_file() {
        return;
    }
    let Some(rc_exe) = find_windows_rc_exe() else {
        println!("cargo:warning=rc.exe not found; skipping Windows .exe icon embedding");
        return;
    };
    let res_path = out_dir.join("app_icon.res");
    let status = std::process::Command::new(&rc_exe)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_path)
        .arg(&rc_path)
        .status();
    if matches!(status, Ok(s) if s.success()) && res_path.is_file() {
        println!("cargo:rustc-link-arg-bins={}", res_path.display());
    } else {
        println!("cargo:warning=rc.exe failed to compile app.rc");
    }
}
