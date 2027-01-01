extern crate cmake;
use cmake::Config;
use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    // Logging every event makes tasks and channels several times slower.
    let log = if env::var("PROFILE").unwrap() == "release" { "OFF" } else { "ON" };
    let dst = Config::new(".")
        .define("BUILD_TESTS", "ON") // Enable the test option we added
        .define("TY_DEBUG_LOG", log)
        .build();

    // 1. Define the "pretty" path: target/<profile>/lib, where tyc looks for it.
    // The depth of OUT_DIR below target/<profile>/build depends on the Cargo
    // version (<pkg>-<hash>/out or <pkg>/<hash>/out), so search, don't count.
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let pretty_path = out_dir
        .ancestors()
        .find(|p| p.ends_with("build"))
        .and_then(|build| build.parent())
        .expect("OUT_DIR is not inside target/<profile>/build")
        .join("lib");

    // 2. Create the directory if it doesn't exist
    fs::create_dir_all(&pretty_path).unwrap();

    // 3. Copy the file
    let lib_name = if cfg!(target_os = "windows") {
        "runtime.lib"
    } else {
        "libruntime.a"
    };
    let src_path = dst.join("lib").join(lib_name);

    let dest_path = pretty_path.join(lib_name);
    fs::copy(&src_path, &dest_path).expect("Failed to copy library to pretty path");

    // 4. Locate every test binary CMake installed under bin/.
    // CMake installs them as <dst>/bin/<name> (or <name>.exe on Windows).
    // We read the directory so build.rs never needs to know the list — it is
    // the single source of truth that lives in CMakeLists.txt.
    let bin_dir = dst.join("bin");
    let entries = fs::read_dir(&bin_dir)
        .map(|read_dir| read_dir.collect::<Vec<_>>())
        .unwrap_or_default();

    for entry in entries {
        let entry = entry.expect("Failed to read bin dir entry");
        let path = entry.path();

        // Skip non-files and non-executables (e.g. .pdb on Windows).
        if !path.is_file() {
            continue;
        }
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        if !ext.is_empty() && ext != "exe" {
            continue;
        }

        // Derive an ALL_CAPS env-var-safe key from the stem, e.g.
        //   test_net_stress -> C_TEST_PATH_TEST_NET_STRESS
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .expect("Non-UTF8 binary name");
        let key = format!("C_TEST_PATH_{}", stem.to_uppercase());

        // 5. Emit each path so lib.rs can retrieve it with env!().
        println!("cargo:rustc-env={}={}", key, path.display());
    }

    // 6. Tell Cargo to look in the pretty path
    println!("cargo:rustc-link-search=native={}", pretty_path.display());
    println!("cargo:rustc-link-lib=static=runtime");
}
