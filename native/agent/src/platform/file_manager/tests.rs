use super::{configured, split_arguments, split_command_line};

#[test]
fn placeholders_stay_one_argument_and_are_never_interpreted() {
    let path = "/d/it's {dir} $(id) \"x\".zip";
    for (template, expected) in [
        (
            "nautilus --select {path}",
            vec!["nautilus", "--select", path],
        ),
        // 占位符已在引号里，或与开关连写。
        (
            "'/opt/My FM/fm' --at=\"{path}\" {dir}",
            vec!["/opt/My FM/fm", &format!("--at={path}"), "/d"],
        ),
        (
            "open -a \"Path Finder\" '{path}'",
            vec!["open", "-a", "Path Finder", path],
        ),
        (r"  /opt/My\ FM/fm ''  ", vec!["/opt/My FM/fm", ""]),
    ] {
        assert_eq!(split_arguments(template, path, "/d").unwrap(), expected);
    }
    assert_eq!(split_arguments("fm \"{path}", path, "/d"), None);
}

#[test]
fn windows_arguments_keep_the_quoting_the_user_wrote() {
    let path = r"D:\My Files\a & b.zip";
    for (template, program, arguments) in [
        // Total Commander，引号由用户写在开关后面。
        (
            r#""D:\TotalCMD64\Totalcmd64.exe" /A /P /T /R="{path}""#,
            r"D:\TotalCMD64\Totalcmd64.exe",
            r#"/A /P /T /R="D:\My Files\a & b.zip""#,
        ),
        // 设置页的示例：占位符不加引号。
        (
            r#""C:\Program Files\GPSoftware\Directory Opus\dopusrt.exe" /cmd Go {path} NEW"#,
            r"C:\Program Files\GPSoftware\Directory Opus\dopusrt.exe",
            r#"/cmd Go "D:\My Files\a & b.zip" NEW"#,
        ),
        (
            "explorer.exe /select,{path}",
            "explorer.exe",
            r#"/select,"D:\My Files\a & b.zip""#,
        ),
        // 盘符根目录：末尾反斜杠不能吞掉后面的引号。
        ("fm.exe {dir} /x", "fm.exe", r#""D:\\" /x"#),
        (r#"fm.exe "{dir}" /x"#, "fm.exe", r#""D:\\" /x"#),
        ("fm.exe", "fm.exe", ""),
    ] {
        assert_eq!(
            split_command_line(template, path, r"D:\"),
            Some((program.to_owned(), arguments.to_owned())),
            "{template}"
        );
    }
    for broken in [
        r#""C:\fm.exe {path}"#,
        r#"fm.exe "{path}"#,
        r#""" {path}"#,
        " ",
    ] {
        assert_eq!(split_command_line(broken, path, r"D:\"), None, "{broken}");
    }
    // 批处理文件经 cmd.exe 运行，会展开文件名里的 `%NAME%`。
    for (program, started) in [("fm.exe", true), ("fm.CMD", false), ("fm.bat.", false)] {
        let template = format!("{program} {{path}}");
        let line = split_command_line(&template, r"D:\%PATH%.zip", r"D:\");
        assert_eq!(line.is_some(), started, "{program}");
        assert!(split_command_line(&template, path, r"D:\").is_some());
    }
}

/// 系统拉起的通知回调进程没有 agent 的环境变量：命令须取自传入的目录，而不是默认安装的目录。
#[test]
fn command_is_read_from_the_given_data_directory() {
    let dir = std::env::temp_dir().join(format!("fluxdown-fm-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    for (saved, expected) in [("fm {path}", Some("fm {path}")), ("  ", None)] {
        let state = serde_json::json!({
            "preferences": { "revision": 1, "values": { "reveal_file_cmd": saved } }
        });
        std::fs::write(dir.join("agent-state.json"), state.to_string()).unwrap();
        assert_eq!(configured(Some(&dir)).as_deref(), expected);
    }
    std::fs::remove_dir_all(&dir).unwrap();
}
