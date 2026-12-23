use super::*;
use crate::test_support;
use std::fs;

struct Rig(tempfile::TempDir);

impl Rig {
    /// 文件相对临时目录写，`home` 是全局的，`work` 是项目的。
    fn new(files: &[(&str, &str)]) -> Self {
        let root = tempfile::tempdir().unwrap();
        for (path, text) in files {
            let path = root.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        Self(root)
    }

    fn sources(&self) -> Sources {
        let project = self.0.path().join("work");
        Sources::new(&self.0.path().join("home"), Some(&project))
    }

    /// 载入的角色，和去掉目录之后的提醒。
    fn load(&self, trusted: bool) -> (Vec<Role>, Vec<String>) {
        let tools = ["read", "bash", "find"].map(String::from);
        let offer = Offer {
            tools: &tools,
            catalog: &test_support::catalog(),
        };
        let loaded = self.sources().load(trusted, &offer);
        let root = format!("{}/", self.0.path().display());
        let warnings = loaded.warnings.iter();
        let warnings = warnings.map(|warning| warning.replace(&root, ""));
        (loaded.roles, warnings.collect())
    }
}

fn names(roles: &[Role]) -> Vec<&str> {
    roles.iter().map(|role| role.name.as_str()).collect()
}

/// 名字、说明折成一行，工具认 Claude Code 的叫法，Windows 换行也能读。
#[test]
fn a_role_file_sets_everything() {
    let text = "---\nname: vision\ndescription: >\n  reads\n  screenshots\ntools: Read, Glob\nmodel: flash\nthinking: max\ncolor: blue\n---\n\nOnly look.\n";
    let rig = Rig::new(&[("home/agents/a.md", &text.replace('\n', "\r\n"))]);
    let (roles, warnings) = rig.load(false);
    assert!(warnings.is_empty(), "{warnings:?}");
    let role = &roles[0];
    assert_eq!(role.name, "vision");
    assert_eq!(role.description, "reads screenshots");
    assert_eq!(role.instructions, "Only look.");
    assert_eq!(role.tools, Tools::Only(vec!["read".into(), "find".into()]));
    assert_eq!(role.model.as_deref(), Some("flash"));
    assert_eq!(role.thinking, Some(ThinkingLevel::Max));
}

/// 只有 description 是必须的，其余同主会话。
#[test]
fn what_is_left_out_follows_the_parent() {
    let text = "---\ndescription: d\nmodel: inherit\n---";
    let rig = Rig::new(&[("home/agents/by-file-name.md", text)]);
    let (roles, warnings) = rig.load(false);
    assert!(warnings.is_empty(), "{warnings:?}");
    let role = &roles[0];
    assert_eq!(role.name, "by-file-name");
    assert_eq!(role.instructions, "");
    assert_eq!(role.tools, Tools::All);
    assert_eq!((&role.model, role.thinking), (&None, None));
}

#[test]
fn project_roles_need_trust_and_win() {
    let role = |about: &str| format!("---\nname: same\ndescription: {about}\n---\n");
    let (ours, theirs) = (role("project"), role("global"));
    let rig = Rig::new(&[
        ("work/agents/x.md", &ours),
        ("home/agents/y.md", &theirs),
        ("home/agents/z.md", "---\ndescription: d\n---\n"),
    ]);
    let directory = rig.0.path().join("work/agents");
    assert_eq!(rig.sources().project_files(), [directory]);
    for (trusted, expected) in [(false, "global"), (true, "project")] {
        let (roles, warnings) = rig.load(trusted);
        assert_eq!(names(&roles), ["same", "z"]);
        assert_eq!(roles[0].description, expected);
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    // 没有角色文件的目录不必问。
    let rig = Rig::new(&[("work/agents/notes.txt", "x")]);
    assert!(rig.sources().project_files().is_empty());
}

#[test]
fn problems_are_reported_with_the_way_out() {
    let head = |lines: &str| format!("---\ndescription: d\n{lines}\n---\nbody");
    let gone = "，没有载入";
    for (text, expected) in [
        (
            "no head".into(),
            format!("开头没有用 --- 括起来的头部{gone}"),
        ),
        (
            "---\nname: x\n---\n".into(),
            format!("缺少 description{gone}"),
        ),
        (
            head("name: two words"),
            format!("名字不能为空或含空白：\"two words\"{gone}"),
        ),
        (
            head("tools: [Task]"),
            format!("tools 里没有能用的工具{gone}"),
        ),
        (
            head("tools: read, grep"),
            "工具 grep 没有启用或者子代理不能用，已忽略；要启用时在 defaultTools 里加 \"+grep\""
                .into(),
        ),
        (
            head("model: gpt"),
            "不能用模型 gpt（没有这个模型），改用主会话的".into(),
        ),
        (
            head("effort: huge"),
            "thinking 无效（未知 thinking 档位：huge；可选 off、minimal、low、medium、high、xhigh、max），改用主会话的"
                .into(),
        ),
        (
            head("maxTurns: 3\nhooks: {}"),
            "不支持 hooks、maxTurns，已忽略；可以写的有 name、description、tools、model、thinking"
                .into(),
        ),
    ] {
        let (roles, warnings) = Rig::new(&[("home/agents/r.md", &text)]).load(false);
        let last = warnings.last().unwrap();
        assert_eq!(last, &format!("home/agents/r.md: {expected}"));
        assert_eq!(roles.is_empty(), expected.ends_with(gone), "{expected}");
    }

    let twice = head("name: r");
    let rig = Rig::new(&[("home/agents/a.md", &twice), ("home/agents/b.md", &twice)]);
    let (roles, warnings) = rig.load(false);
    assert_eq!(names(&roles), ["r"]);
    assert_eq!(
        warnings,
        ["home/agents/b.md: 角色 r 在同一个目录里有两份，用前一份"]
    );
}
