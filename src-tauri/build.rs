//! 把内置 Superpowers 技能树编译进二进制（与 qx-server 的 console_assets 同构）。
//!
//! 刻意不引 rust-embed：它只省下本文件这几十行，却多一条必须联网拉的依赖，
//! 而「构建期不需要联网」对自托管分发是硬收益。目录缺失时生成空表并留
//! cargo 警告，而不是编译失败：cargo test / clippy 不该被技能树绑住。
//!
//! 产物形态：`$OUT_DIR/superpowers_skills.rs`，由 superpowers/commands.rs `include!`。
//! 表项是 (相对路径, 文件内容) —— 运行期由 Rust 展开到
//! `<profile>/node_modules/qx-superpowers/skills/`，供第二个
//! `dsh-skill-filesystem` 实例（providerName: superpowers）扫描。

use std::path::{Path, PathBuf};

fn main() {
    tauri_build::build();

    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let skills_root = manifest
        .join("src")
        .join("superpowers")
        .join("assets")
        .join("skills");

    // 监听整个技能目录（含子目录）：目录一定存在，cargo 才会记住这条监听；
    // 技能文件变了才会重新嵌入。
    println!("cargo:rerun-if-changed={}", skills_root.display());

    let mut files = Vec::new();
    collect(&skills_root, &skills_root, &mut files);
    files.sort();

    if files.is_empty() {
        println!(
            "cargo:warning=Superpowers 技能目录为空（{}）；内置技能将不可用",
            skills_root.display()
        );
        std::fs::write(
            out.join("superpowers_skills.rs"),
            "pub static SKILL_FILES: &[(&str, &[u8])] = &[];\n",
        )
        .expect("写生成文件");
        return;
    }

    let mut code = String::from("pub static SKILL_FILES: &[(&str, &[u8])] = &[\n");
    let mut total = 0u64;
    for rel in &files {
        let raw_path = skills_root.join(rel);
        total += std::fs::metadata(&raw_path).map(|m| m.len()).unwrap_or(0);
        code.push_str(&format!(
            "    ({path}, include_bytes!({raw})),\n",
            path = lit_str(rel),
            raw = lit(&raw_path),
        ));
    }
    code.push_str("];\n");
    std::fs::write(out.join("superpowers_skills.rs"), code).expect("写生成文件");
    println!(
        "cargo:warning=嵌入 Superpowers 技能 {} 个文件 / {} B",
        files.len(),
        total
    );
}

fn collect(root: &Path, dir: &Path, out: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect(root, &path, out);
        } else if let Ok(rel) = path.strip_prefix(root) {
            out.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
}

fn lit(path: &Path) -> String {
    format!("r#\"{}\"#", path.display())
}

fn lit_str(text: &str) -> String {
    format!("r#\"{text}\"#")
}
