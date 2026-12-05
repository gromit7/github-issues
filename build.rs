use std::{env, fs, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=app.ico");
    println!("cargo:rerun-if-changed=app.rc");
    let output = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("app.res");
    let mut command = Command::new("rc.exe");
    command.arg("/nologo").arg("/fo").arg(&output).arg("app.rc");
    let result = command
        .status()
        .or_else(|_| {
            let root = env::var_os("ProgramFiles(x86)").expect("Windows SDK required");
            let mut tools: Vec<_> = fs::read_dir(PathBuf::from(root).join("Windows Kits/10/bin"))?
                .filter_map(Result::ok)
                .map(|entry| entry.path().join("x64/rc.exe"))
                .filter(|file| file.is_file())
                .collect();
            tools.sort();
            let compiler = tools.pop().expect("Windows SDK resource compiler required");
            Command::new(compiler)
                .arg("/nologo")
                .arg("/fo")
                .arg(&output)
                .arg("app.rc")
                .status()
        })
        .expect("Run Windows resource compiler");
    assert!(result.success(), "Compile application icon");
    println!("cargo:rustc-link-arg={}", output.display());
}
