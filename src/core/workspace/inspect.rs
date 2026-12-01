// src/workspace/inspect.rs
//! Project language/framework detection and directory filters.

use std::fs;
use std::path::Path;

pub const DEFAULT_IGNORE_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    "dist",
    "build",
    ".cache",
    ".agentbridge",
];

pub fn detect_project_types(root: &Path) -> Vec<String> {
    let mut types = Vec::new();
    if root.join("Cargo.toml").is_file() {
        types.push("rust".into());
    }
    if root.join("package.json").is_file() {
        types.push("node".into());
    }
    if root.join("pyproject.toml").is_file()
        || root.join("requirements.txt").is_file()
        || root.join("setup.py").is_file()
    {
        types.push("python".into());
    }
    if root.join("go.mod").is_file() {
        types.push("go".into());
    }
    if root.join("pom.xml").is_file()
        || root.join("build.gradle").is_file()
        || root.join("build.gradle.kts").is_file()
    {
        types.push("java".into());
    }
    if root.join("CMakeLists.txt").is_file() || has_c_sources(root) {
        types.push("c/c++".into());
    }
    types
}

pub fn has_c_sources(root: &Path) -> bool {
    fs::read_dir(root).into_iter().flatten().flatten().any(|e| {
        let name = e.file_name();
        let name = name.to_string_lossy();
        name.ends_with(".c")
            || name.ends_with(".cc")
            || name.ends_with(".cpp")
            || name.ends_with(".h")
            || name.ends_with(".hpp")
    })
}

pub fn is_ignored_dir(name: &str) -> bool {
    DEFAULT_IGNORE_DIRS
        .iter()
        .any(|d| name.eq_ignore_ascii_case(d))
}

pub fn truncate_line(line: &str) -> String {
    const MAX: usize = 240;
    if line.len() <= MAX {
        line.to_string()
    } else {
        let mut boundary = MAX;
        while !line.is_char_boundary(boundary) {
            boundary -= 1;
        }
        format!("{}…", &line[..boundary])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_truncate_line_short() {
        assert_eq!(truncate_line("hello world"), "hello world");
        assert_eq!(truncate_line("你好世界"), "你好世界");
        let exact_240 = "a".repeat(240);
        assert_eq!(truncate_line(&exact_240), exact_240);
    }

    #[test]
    fn test_truncate_line_ascii_long() {
        let long_ascii = "a".repeat(300);
        let truncated = truncate_line(&long_ascii);
        assert_eq!(truncated, format!("{}…", "a".repeat(240)));
        assert!(truncated.ends_with('…'));
    }

    #[test]
    fn test_truncate_line_chinese_char_boundary_split() {
        // 239 字节 ASCII + '证' (3 字节，跨越字节 239..242) + 更多字符
        // 索引 240 落在 '证' 的内部字节，导致原始实现切片 panic
        let prefix = "a".repeat(239);
        let text = format!("{prefix}证额外内容");
        let truncated = truncate_line(&text);

        assert_eq!(truncated, format!("{prefix}…"));
        assert!(!truncated.contains('证'));
        assert!(truncated.ends_with('…'));
    }

    #[test]
    fn test_truncate_line_emoji_and_mixed_unicode() {
        // Emoji 🦀 为 4 字节（字节区间 238..242），索引 240 落在其内部
        let prefix = "x".repeat(238);
        let text = format!("{prefix}🦀🎉 extra long unicode text");
        let truncated = truncate_line(&text);

        assert_eq!(truncated, format!("{prefix}…"));
        assert!(truncated.ends_with('…'));

        // 超长中文混合测试
        let chinese_text = "中文测试".repeat(30);
        let res = truncate_line(&chinese_text);
        assert!(res.ends_with('…'));
        let content = &res[..res.len() - '…'.len_utf8()];
        assert!(content.len() <= 240);
        assert!(chinese_text.starts_with(content));
    }
}
