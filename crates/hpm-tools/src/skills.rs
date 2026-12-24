//! The skills embedded in the binary (MCP Skills extension, SEP-2640): static
//! public text vendored from happy-platform-skills into `../skills/` by
//! `scripts/sync-skills.mjs`. Serving a file needs no instance and no credential.

use std::sync::LazyLock;

use base64::Engine as _;
use hpm_types::operation::Subject;
use serde_json::{Map, Value};

const MANIFEST: &str = include_str!("../skills/manifest.json");

/// Every vendored file by `<skill>/<path>`.
static FILES: &[(&str, &[u8])] = include!("../skills/embed.rs");

/// File content as `resources/read` returns it.
#[derive(Debug)]
pub enum SkillContent {
    Text(&'static str),
    /// Base64 of a file that is not UTF-8.
    Blob(String),
}

/// One file of a bundled skill.
#[derive(Debug)]
#[non_exhaustive]
pub struct SkillFile {
    /// `skill://<skill>/<path>`, the only spelling that reads this file.
    pub uri: String,
    /// What policy evaluates for this file.
    pub subject: Subject,
    pub mime_type: &'static str,
    /// `sha256:<hex>` of `bytes`, computed when the file was vendored.
    pub digest: String,
    /// The vendored bytes: what the listed digest and size describe.
    pub bytes: &'static [u8],
    pub content: SkillContent,
}

/// One bundled skill.
#[derive(Debug)]
#[non_exhaustive]
pub struct BundledSkill {
    pub name: String,
    /// The `SKILL.md` YAML frontmatter as JSON.
    pub frontmatter: Map<String, Value>,
    /// Its `tools.mcp` names: the skill is served only when all are registered.
    pub tools: Vec<String>,
    /// Every file, `SKILL.md` included.
    pub files: Vec<SkillFile>,
}

impl BundledSkill {
    /// The URI `skills/list` and `skills/get` identify the skill by.
    pub fn uri(&self) -> Option<&str> {
        let prefix = "skill://".len() + self.name.len() + 1;
        self.files
            .iter()
            .map(|f| f.uri.as_str())
            .find(|uri| uri.get(prefix..) == Some("SKILL.md"))
    }
}

fn mime_type(path: &str) -> &'static str {
    match path.rsplit_once('.').map(|(_, ext)| ext) {
        Some("md") => "text/markdown",
        Some("json") => "application/json",
        Some("js") => "text/javascript",
        Some("yaml" | "yml") => "application/yaml",
        _ => "text/plain",
    }
}

fn file(uri: String, path: &str, digest: &str, bytes: &'static [u8]) -> SkillFile {
    let (mime_type, content) = match std::str::from_utf8(bytes) {
        Ok(text) => (mime_type(path), SkillContent::Text(text)),
        Err(_) => (
            "application/octet-stream",
            SkillContent::Blob(base64::engine::general_purpose::STANDARD.encode(bytes)),
        ),
    };
    SkillFile {
        subject: Subject::Resource(uri.clone()),
        uri,
        mime_type,
        digest: digest.to_owned(),
        bytes,
        content,
    }
}

/// The manifest is generated and checked in: a malformed one fails every test.
#[allow(clippy::expect_used)]
fn parse() -> Vec<BundledSkill> {
    let manifest: Value = serde_json::from_str(MANIFEST).expect("skills manifest is JSON");
    let skills = manifest["skills"]
        .as_array()
        .expect("skills manifest lists skills");
    skills
        .iter()
        .map(|skill| {
            let name = skill["name"].as_str().expect("skill name").to_owned();
            let frontmatter = skill["frontmatter"]
                .as_object()
                .expect("skill frontmatter")
                .clone();
            let tools = skill["frontmatter"]["tools"]["mcp"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
            let files = skill["files"]
                .as_array()
                .expect("skill files")
                .iter()
                .map(|entry| {
                    let path = entry["path"].as_str().expect("file path");
                    let digest = entry["digest"].as_str().expect("file digest");
                    let key = format!("{name}/{path}");
                    let (_, bytes) = FILES
                        .iter()
                        .find(|(k, _)| *k == key)
                        .expect("every listed file is embedded");
                    file(format!("skill://{key}"), path, digest, bytes)
                })
                .collect();
            BundledSkill {
                name,
                frontmatter,
                tools,
                files,
            }
        })
        .collect()
}

/// All bundled skills, sorted by name.
pub fn bundled() -> &'static [BundledSkill] {
    static BUNDLED: LazyLock<Vec<BundledSkill>> = LazyLock::new(parse);
    &BUNDLED
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_embedded_file_is_listed_and_matches_the_manifest_size() {
        let manifest: Value = serde_json::from_str(MANIFEST).expect("manifest");
        let listed: Vec<(String, u64)> = manifest["skills"]
            .as_array()
            .expect("skills")
            .iter()
            .flat_map(|s| {
                s["files"].as_array().expect("files").iter().map(|f| {
                    (
                        format!(
                            "{}/{}",
                            s["name"].as_str().expect("name"),
                            f["path"].as_str().expect("path")
                        ),
                        f["size"].as_u64().expect("size"),
                    )
                })
            })
            .collect();
        let embedded: Vec<(String, u64)> = FILES
            .iter()
            .map(|(k, b)| ((*k).to_owned(), b.len() as u64))
            .collect();
        assert_eq!(embedded, listed);
    }

    #[test]
    fn every_skill_has_a_skill_md_under_its_own_name() {
        assert!(!bundled().is_empty());
        for skill in bundled() {
            assert_eq!(
                skill.uri(),
                Some(format!("skill://{}/SKILL.md", skill.name).as_str())
            );
            assert_eq!(skill.frontmatter["name"], skill.name.as_str());
        }
    }
}
