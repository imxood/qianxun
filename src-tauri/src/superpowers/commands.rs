//! 内置 Superpowers 技能部署：技能树落盘 + patch 行维护 + 状态核对。
//!
//! 与联网搜索（websearch）同一套部署模型：宿主托管（千寻写 patch 行 +
//! 幂等落盘 profile node_modules），包不经过包管理器、不进 dsh.profile.bundles。
//!
//! patch 一次插两行：
//! - `qx-superpowers` —— 本包（Host 半段）：每个会话注入 superpowers 的
//!   bootstrap（上游 Claude Code 靠 SessionStart hook 注入，DSH 无钩子，
//!   改用 `ctx.systemPrompt.context` 物化成 user 角色的持久快照）；
//! - `superpowers-skills` —— 第二个 `dsh-skill-filesystem` 实例
//!   （providerName: superpowers，includeDefaultRoots: false，
//!   bundledSkillDir 指向本包 skills/），只暴露 vendored 的 15 个技能。
//!
//! 技能树是编译期内嵌（build.rs 生成 include_bytes! 表），运行期展开到
//! profile：升级千寻 = 升级技能集，profile 副本按内容指纹自愈。

use std::path::{Path, PathBuf};

use serde::Serialize;
use tauri::{AppHandle, Manager};

use crate::error::{Error, Result};
use crate::harness::{self, DEFAULT_PROFILE};
use crate::settings::Settings;

const PLUGIN_ID: &str = "qx-superpowers";
const PLUGIN_PACKAGE_JSON: &str = include_str!("assets/package.json");
const PLUGIN_INDEX: &str = include_str!("assets/dsh/index.js");
const PLUGIN_LICENSE: &str = include_str!("assets/LICENSE-superpowers");
const PLUGIN_PROVENANCE: &str = include_str!("assets/PROVENANCE.md");

// 编译期内嵌的技能表：(相对路径, 内容)。由 build.rs 生成。
include!(concat!(env!("OUT_DIR"), "/superpowers_skills.rs"));

/// 已部署文件清单：升级时据此裁剪旧版残留（只删自己写过的）。
const MANIFEST_FILE: &str = ".qx-superpowers-manifest.json";

/// patch 受管块头：定位锚 + 幂等替换的起点。
const BLOCK_HEAD: &str = "# 内置 Superpowers 技能（qx-superpowers）：由千寻写入，请勿手工编辑";
/// patch 受管块尾：块内只有本包的两行 insert，边界显式收口，
/// 避免「下一个 # 注释行」这种猜法吞掉别的受管块。
const BLOCK_FOOT: &str = "# <<< qx-superpowers（以上为千寻写入的 Superpowers 技能块）";

/// Superpowers 状态：部署事实 + DSH 运行态。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SuperpowersStatus {
    /// 插件文件已在 profile node_modules 就位。
    pub deployed: bool,
    /// cordis.patch.yml 已含本包的受管块。
    pub patch_entry: bool,
    pub plugin_dir: String,
    /// 已落盘的技能数（vendored 全量）。
    pub skill_count: usize,
    /// DSH 进程当前是否在跑（跑着则需重启才加载）。
    pub dsh_running: bool,
}

/// 部署（幂等）：写插件文件 + 技能树 + 确保 patch 行。返回最新状态。
#[tauri::command]
pub fn superpowers_deploy(app: AppHandle) -> Result<SuperpowersStatus> {
    let state = app.state::<crate::AppState>();
    let settings = state.settings.lock().unwrap().clone();
    deploy(&app, &settings)?;
    Ok(status(&app, &settings))
}

/// 状态核对：不落盘、不重启。
#[tauri::command]
pub fn superpowers_status(app: AppHandle) -> Result<SuperpowersStatus> {
    let state = app.state::<crate::AppState>();
    let settings = state.settings.lock().unwrap().clone();
    Ok(status(&app, &settings))
}

/// 启动自愈/保活：Superpowers 是安装包内置能力，每次启动幂等确保。
/// profile 尚未就绪（首次安装未跑 DSH）时静默跳过；失败只记日志。
pub fn ensure(app: &AppHandle) {
    let settings = {
        let state = app.state::<crate::AppState>();
        let Ok(guard) = state.settings.try_lock() else {
            return;
        };
        guard.clone()
    };
    let Ok(plugin_dir) = plugin_dir(app, &settings) else {
        return; // profile 尚不存在：首次启动流程稍后会再触发。
    };
    let Ok(patch) = patch_path(app, &settings) else {
        return;
    };
    // 内容指纹自愈：文件存在 ≠ 内容最新。升级千寻（内嵌常量随重编译变化）
    // 或 debug 期间改 assets 后，profile 副本会静默滞后，DSH 加载的永远是
    // 旧文件。逐文件比对，不一致即强制重写部署。
    let stale = plugin_stale(&plugin_dir);
    if stale {
        crate::logging::log("info", "内置 Superpowers 技能副本过期，重新部署");
        if let Err(cause) = deploy(app, &settings) {
            crate::logging::log("warn", &format!("内置 Superpowers 重部署失败：{cause}"));
            return;
        }
    }
    // 文件已就位：补/对齐 patch 行（技能目录随 profile 位置变化）。
    let skills_dir = plugin_dir.join("skills");
    match update_patch(&patch, &skills_dir) {
        Ok(true) => crate::logging::log("info", "内置 Superpowers patch 已写入"),
        Ok(false) => {}
        Err(cause) => {
            crate::logging::log("warn", &format!("内置 Superpowers patch 写入失败：{cause}"))
        }
    }
}

// ---- 内部 ----

/// profile 副本是否与编译期内置不一致（任一文件缺失或内容不同 = 过期）。
/// 内容比对是微秒级开销，换取「升级/改动必然生效」的硬保证。
fn plugin_stale(plugin_dir: &Path) -> bool {
    let fixed: [(&str, &str); 4] = [
        ("package.json", PLUGIN_PACKAGE_JSON),
        ("dsh/index.js", PLUGIN_INDEX),
        ("LICENSE-superpowers", PLUGIN_LICENSE),
        ("PROVENANCE.md", PLUGIN_PROVENANCE),
    ];
    if fixed
        .iter()
        .any(|(rel, want)| read_text(&plugin_dir.join(rel)).as_deref() != Some(*want))
    {
        return true;
    }
    SKILL_FILES.iter().any(|(rel, want)| {
        read_bytes(&plugin_dir.join("skills").join(rel)).as_deref() != Some(*want)
    })
}

fn read_text(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

fn read_bytes(path: &Path) -> Option<Vec<u8>> {
    std::fs::read(path).ok()
}

fn deploy(app: &AppHandle, settings: &Settings) -> Result<()> {
    let plugin_dir = plugin_dir(app, settings)?;
    deploy_to(&plugin_dir)?;
    let patch = patch_path(app, settings)?;
    update_patch(&patch, &plugin_dir.join("skills"))?;
    Ok(())
}

/// 展开技能树 + 固定文件到插件目录（幂等覆盖 + 旧版残留裁剪）。
/// 纯文件操作，便于单测（不依赖 AppHandle）。
fn deploy_to(plugin_dir: &Path) -> Result<()> {
    std::fs::create_dir_all(plugin_dir.join("dsh"))
        .and_then(|_| std::fs::create_dir_all(plugin_dir.join("skills")))
        .map_err(|cause| Error::Bridge(format!("建 Superpowers 插件目录失败：{cause}")))?;

    std::fs::write(plugin_dir.join("package.json"), PLUGIN_PACKAGE_JSON)
        .and_then(|_| std::fs::write(plugin_dir.join("dsh").join("index.js"), PLUGIN_INDEX))
        .and_then(|_| std::fs::write(plugin_dir.join("LICENSE-superpowers"), PLUGIN_LICENSE))
        .and_then(|_| std::fs::write(plugin_dir.join("PROVENANCE.md"), PLUGIN_PROVENANCE))
        .map_err(|cause| Error::Bridge(format!("写 Superpowers 插件文件失败：{cause}")))?;

    let mut deployed: Vec<String> = Vec::with_capacity(SKILL_FILES.len());
    for (rel, bytes) in SKILL_FILES {
        let target = plugin_dir.join("skills").join(rel);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|cause| Error::Bridge(format!("建 Superpowers 技能目录失败：{cause}")))?;
        }
        // 内容一致则跳过写入：启动时 81 个文件全量比对，写放大只发生在变化时。
        if read_bytes(&target).as_deref() != Some(*bytes) {
            std::fs::write(&target, bytes).map_err(|cause| {
                Error::Bridge(format!("写 Superpowers 技能文件失败（{rel}）：{cause}"))
            })?;
        }
        deployed.push(format!("skills/{rel}"));
    }

    // 裁剪旧版残留：只删「上一版清单里有、这一版没有」的文件，不碰用户自己
    // 往里放的东西。
    prune_stale(plugin_dir, &deployed);

    let manifest = serde_json::json!({ "files": deployed });
    let _ = std::fs::write(
        plugin_dir.join(MANIFEST_FILE),
        serde_json::to_vec_pretty(&manifest).unwrap_or_default(),
    );
    Ok(())
}

/// 按上一版清单裁剪旧文件（并清理随之空掉的目录）。
fn prune_stale(plugin_dir: &Path, current: &[String]) {
    let Ok(text) = std::fs::read_to_string(plugin_dir.join(MANIFEST_FILE)) else {
        return;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return;
    };
    let Some(previous) = value.get("files").and_then(|v| v.as_array()) else {
        return;
    };
    for item in previous {
        let Some(rel) = item.as_str() else { continue };
        if current.iter().any(|now| now == rel) {
            continue;
        }
        let path = plugin_dir.join(rel);
        let _ = std::fs::remove_file(&path);
        if let Some(parent) = path.parent() {
            let _ = std::fs::remove_dir(parent);
        }
    }
}

fn profile_dir(app: &AppHandle, settings: &Settings) -> Result<PathBuf> {
    let dir = harness::dsh_home(app, settings)
        .join("profiles")
        .join(DEFAULT_PROFILE);
    if !dir.is_dir() {
        return Err(Error::Bridge(format!(
            "DSH profile 目录不存在：{}。请先完成 DSH 安装并至少启动一次。",
            dir.display()
        )));
    }
    Ok(dir)
}

fn plugin_dir(app: &AppHandle, settings: &Settings) -> Result<PathBuf> {
    Ok(profile_dir(app, settings)?
        .join("node_modules")
        .join(PLUGIN_ID))
}

fn patch_path(app: &AppHandle, settings: &Settings) -> Result<PathBuf> {
    Ok(profile_dir(app, settings)?.join("cordis.patch.yml"))
}

/// patch 文本级维护（块级替换）：已有受管块（BLOCK_HEAD…BLOCK_FOOT）整体替换；
/// 没有则文末追加。内容无变化不落盘。返回是否发生了写入。
///
/// 块内容两行 insert：
/// - `qx-superpowers` = 本包（bootstrap 注入）；
/// - `superpowers-skills` = 第二个 skill-filesystem 实例，providerName
///   `superpowers`，只扫本包 skills/（includeDefaultRoots: false）。
fn update_patch(patch: &Path, skills_dir: &Path) -> Result<bool> {
    let text = std::fs::read_to_string(patch).unwrap_or_default();
    let lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let updated = if let Some(start) = lines.iter().position(|line| line.trim() == BLOCK_HEAD) {
        // 有受管块 → 整块替换（BLOCK_HEAD…BLOCK_FOOT 闭区间）。块外内容
        // 原样保留，块后别人的条目不会被吞。BLOCK_FOOT 缺失（半截写坏的
        // 块）时按「块到文件尾」处理：宁可覆盖掉残块，也不能留两个同 id
        // 条目让 DSH 拒绝启动。
        let end = lines[start + 1..]
            .iter()
            .position(|line| line.trim() == BLOCK_FOOT)
            .map(|offset| start + 1 + offset)
            .unwrap_or(lines.len());
        let mut next: Vec<String> = lines[..start].to_vec();
        next.extend(block(skills_dir).lines().map(str::to_owned));
        next.extend(lines[end + 1..].iter().cloned());
        render(&next)
    } else {
        // 无受管块：正文无实质内容（只有 [] / 注释 / 空行）→ 整体重写为
        // 受管块（[] 与条目混排是非法 YAML，DSH 会拒绝启动）；否则文末
        // 追加。
        let body: String = text
            .lines()
            .filter(|line| {
                let trimmed = line.trim();
                !trimmed.is_empty() && !trimmed.starts_with('#') && trimmed != "[]"
            })
            .collect::<Vec<_>>()
            .join("\n");
        if body.is_empty() {
            block(skills_dir)
        } else {
            let mut out = text.trim_end().to_owned();
            out.push_str("\n\n");
            out.push_str(&block(skills_dir));
            out
        }
    };
    if updated == text {
        return Ok(false);
    }
    std::fs::write(patch, updated)
        .map_err(|cause| Error::Bridge(format!("写 cordis.patch.yml 失败：{cause}")))?;
    Ok(true)
}

/// 受管块文本。skills_dir 随 profile 位置变化 → 每次对齐当前绝对路径。
fn block(skills_dir: &Path) -> String {
    let dir = yaml_str(&skills_dir.to_string_lossy().replace('\\', "/"));
    format!(
        "{BLOCK_HEAD}\n\
         - insert:\n\
         \x20   - id: {PLUGIN_ID}\n\
         \x20     name: {PLUGIN_ID}\n\
         \x20   - id: superpowers-skills\n\
         \x20     name: '@deepseek-ai/dsh-skill-filesystem'\n\
         \x20     config:\n\
         \x20       providerName: superpowers\n\
         \x20       includeDefaultRoots: false\n\
         \x20       bundledSkillDir: {dir}\n\
         {BLOCK_FOOT}\n"
    )
}

fn render(lines: &[String]) -> String {
    let mut out = lines.join("\n");
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

/// YAML 双引号串：反斜杠是转义符，统一正斜杠（Node/Windows 均接受）。
fn yaml_str(raw: &str) -> String {
    format!("\"{}\"", raw.replace('\\', "/").replace('"', ""))
}

fn status(app: &AppHandle, settings: &Settings) -> SuperpowersStatus {
    let deployed = plugin_dir(app, settings)
        .map(|dir| dir.join("dsh").join("index.js").is_file())
        .unwrap_or(false);
    let patch_text = patch_path(app, settings)
        .and_then(|path| std::fs::read_to_string(path).map_err(|_| Error::Bridge(String::new())))
        .unwrap_or_default();
    let patch_entry = patch_text.contains(BLOCK_HEAD);
    let skill_count = plugin_dir(app, settings)
        .map(|dir| {
            std::fs::read_dir(dir.join("skills"))
                .map(|entries| {
                    entries
                        .flatten()
                        .filter(|entry| entry.path().is_dir())
                        .count()
                })
                .unwrap_or(0)
        })
        .unwrap_or(0);
    SuperpowersStatus {
        deployed,
        patch_entry,
        plugin_dir: plugin_dir(app, settings)
            .map(|dir| dir.display().to_string())
            .unwrap_or_default(),
        skill_count,
        dsh_running: matches!(
            app.state::<crate::AppState>().harness.supervisor.status(),
            crate::harness::supervisor::Status::Starting
                | crate::harness::supervisor::Status::Ready { .. }
                | crate::harness::supervisor::Status::Restarting { .. }
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("qx-sp-{tag}-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect_files(&path, out);
            } else {
                out.push(path);
            }
        }
    }

    #[test]
    fn 技能树落盘且内容指纹新鲜() {
        let dir = temp_dir("deploy");
        let plugin = dir.join("qx-superpowers");
        assert!(plugin_stale(&plugin), "空目录应判定过期");
        deploy_to(&plugin).unwrap();
        assert!(!plugin_stale(&plugin), "落盘后应判定新鲜");
        let mut written = Vec::new();
        collect_files(&plugin.join("skills"), &mut written);
        assert_eq!(written.len(), SKILL_FILES.len(), "落盘文件数应与内嵌表一致");
        for (rel, bytes) in SKILL_FILES {
            let target = plugin.join("skills").join(rel);
            assert_eq!(std::fs::read(&target).unwrap(), *bytes, "{rel} 内容不一致");
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn 旧版残留按清单裁剪() {
        let dir = temp_dir("prune");
        let plugin = dir.join("qx-superpowers");
        deploy_to(&plugin).unwrap();
        // 模拟旧版留下、这一版没有的文件。
        let stale = plugin.join("skills").join("old-skill").join("SKILL.md");
        std::fs::create_dir_all(stale.parent().unwrap()).unwrap();
        std::fs::write(&stale, b"stale").unwrap();
        let manifest = plugin.join(MANIFEST_FILE);
        let mut value: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&manifest).unwrap()).unwrap();
        value["files"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::Value::String(
                "skills/old-skill/SKILL.md".to_owned(),
            ));
        std::fs::write(&manifest, serde_json::to_vec(&value).unwrap()).unwrap();

        deploy_to(&plugin).unwrap();
        assert!(!stale.exists(), "清单里的旧文件应被裁剪");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn patch块维护幂等且不吞其它条目() {
        let dir = temp_dir("patch");
        let patch = dir.join("cordis.patch.yml");
        let other = "# 内置联网搜索（qx-websearch）：由千寻写入，请勿手工编辑\n- id: web\n  config:\n    searchProvider: qx-websearch\n";
        std::fs::write(&patch, other).unwrap();

        let skills = dir
            .join("node_modules")
            .join("qx-superpowers")
            .join("skills");
        assert!(update_patch(&patch, &skills).unwrap());
        let text = std::fs::read_to_string(&patch).unwrap();
        assert!(text.contains("id: qx-superpowers"));
        assert!(text.contains("id: superpowers-skills"));
        assert!(text.contains("providerName: superpowers"));
        assert!(text.contains("includeDefaultRoots: false"));
        assert!(text.contains("bundledSkillDir: \""));
        assert!(
            text.contains("searchProvider: qx-websearch"),
            "别的条目不得被吞"
        );

        // 再跑一次 → 幂等（内容不变不落盘）。
        assert!(!update_patch(&patch, &skills).unwrap());
        let text = std::fs::read_to_string(&patch).unwrap();
        assert_eq!(text.matches("id: qx-superpowers").count(), 1);
        assert_eq!(text.matches("id: superpowers-skills").count(), 1);

        // 块后追加别人的内容 → 再更新时既不得吞掉，也不得重复写（受管块
        // 已是最新 → 无变化 → 不落盘）。
        let mut text = std::fs::read_to_string(&patch).unwrap();
        text.push_str("# 别人的块\n- id: other\n");
        std::fs::write(&patch, text).unwrap();
        assert!(!update_patch(&patch, &skills).unwrap());
        let text = std::fs::read_to_string(&patch).unwrap();
        assert!(text.contains("id: other"), "块后的其它条目不得被吞");
        assert!(text.contains("searchProvider: qx-websearch"));
        assert_eq!(text.matches("id: qx-superpowers").count(), 1);

        // skills 目录变了（换 profile）→ 受管块里的绝对路径要跟着更新。
        let moved = dir
            .join("node_modules")
            .join("qx-superpowers-2")
            .join("skills");
        assert!(update_patch(&patch, &moved).unwrap());
        let text = std::fs::read_to_string(&patch).unwrap();
        assert!(text.contains("qx-superpowers-2"), "路径变化必须落到受管块");
        assert!(text.contains("id: other"), "块后的其它条目不得被吞");

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn 空模板写入完整块() {
        let dir = temp_dir("empty");
        let patch = dir.join("cordis.patch.yml");
        std::fs::write(&patch, "[]\n").unwrap();
        let skills = dir.join("skills");
        assert!(update_patch(&patch, &skills).unwrap());
        let text = std::fs::read_to_string(&patch).unwrap();
        assert!(!text.contains("[]"), "[] 残留会产出非法 YAML：{text}");
        assert!(text.contains(BLOCK_HEAD));
        assert!(text.contains(BLOCK_FOOT));
        std::fs::remove_dir_all(&dir).ok();
    }
}
