// Shared by the boot stages' build scripts (included with #[path]): embeds
// the loader's own security version number and the minimum config SVN it
// accepts (DESIGN.md, "Security version number and anti-rollback").
//
// Release builds take both from bootloader/svn.txt. The variables
// OPTIMAL_BOOT_LOADER_SVN and OPTIMAL_BOOT_MIN_CONFIG_SVN override them for
// test loaders only.

pub fn write_svns() {
    let file =
        std::path::Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("../svn.txt");
    println!("cargo:rerun-if-env-changed=OPTIMAL_BOOT_LOADER_SVN");
    println!("cargo:rerun-if-env-changed=OPTIMAL_BOOT_MIN_CONFIG_SVN");
    println!("cargo:rerun-if-changed={}", file.display());
    // `loader <n>` and `min-config <n>`, `#` starts a comment.
    let text = std::fs::read_to_string(&file).expect("read bootloader/svn.txt");
    let mut loader_svn = None;
    let mut min_config = None;
    for line in text
        .lines()
        .map(|l| l.split('#').next().unwrap().trim())
        .filter(|l| !l.is_empty())
    {
        let (k, v) = line.split_once(' ').expect("svn.txt: `<key> <number>`");
        let v: u64 = v.trim().parse().expect("svn.txt: a decimal u64");
        let slot = match k {
            "loader" => &mut loader_svn,
            "min-config" => &mut min_config,
            _ => panic!("svn.txt: unknown key {k}"),
        };
        assert!(slot.replace(v).is_none(), "svn.txt: {k} given twice");
    }
    let pick = |var: &str, file: Option<u64>| -> u64 {
        match std::env::var(var) {
            Ok(v) => v.parse().unwrap_or_else(|_| panic!("{var}: a decimal u64")),
            Err(_) => file.unwrap_or_else(|| panic!("svn.txt lacks the value {var} overrides")),
        }
    };
    let out = format!(
        "pub const LOADER_SVN: u64 = {};\npub const MIN_CONFIG_SVN: u64 = {};\n",
        pick("OPTIMAL_BOOT_LOADER_SVN", loader_svn),
        pick("OPTIMAL_BOOT_MIN_CONFIG_SVN", min_config)
    );
    let dest = std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join("svn.rs");
    std::fs::write(dest, out).unwrap();
}
