use crate::{
    service::{self, Service},
    terminal::{line, quoted, trusted},
    viewer::Viewer,
};
use evernook_host::{adapters, connect, profiles};
use evernook_memory::owner;
use evernook_models::Models;
use evernook_storage::{Ledger, Result, turn_partner};
use serde_json::json;
use std::{
    process::{Command, Stdio},
    sync::Arc,
};

fn open(url: &str, launch: bool) {
    #[cfg(windows)]
    let mut command = {
        use std::os::windows::process::CommandExt;
        let file = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_default())
            .join("explorer.exe");
        let mut command = Command::new(file);
        command.creation_flags(0x08000000);
        command
    };
    #[cfg(target_os = "macos")]
    let mut command = Command::new("/usr/bin/open");
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut command = Command::new("/usr/bin/xdg-open");
    if launch
        && let Ok(mut process) = command
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
    {
        std::thread::spawn(move || {
            let _ = process.wait();
        });
    } else {
        println!("请在本机浏览器打开临时链接，勿转发。\n{url}");
    }
}

fn original(book: &Ledger, hide: bool) -> Result<()> {
    trusted()?;
    println!("本机核对包含 Private 原话，请注意屏幕隐私。");
    let input = line(if hide {
        "原话的完整 ID，回车取消 > "
    } else {
        "正文关键词，回车取消 > "
    })?;
    let key = input.trim();
    if key.is_empty() {
        return Ok(());
    }
    if !hide {
        let page = owner(book, "originals", &json!({"search":key}))?;
        println!("匹配 {} 条", page["total"]);
        for item in page["items"].as_array().ok_or("invalid_projection")? {
            println!("{}", quoted(item));
        }
        return Ok(());
    }
    println!("{}", quoted(&owner(book, "original", &json!({"id":key}))?));
    let partner = book.read(|db| turn_partner(db, key, false))?;
    if let Some(other) = &partner {
        println!(
            "同轮原话 {}",
            quoted(&owner(book, "original", &json!({"id":other}))?)
        );
    }
    println!("隐藏后，引用该原话的记忆会停用。账本保留原始记录，外部已读取的副本不受影响。");
    match line(if partner.is_some() {
        "输入 hide 隐藏指定原话，hide-turn 隐藏整轮，回车取消 > "
    } else {
        "输入 hide 隐藏指定原话，回车取消 > "
    })?
    .trim()
    {
        "hide" => book.hide(key, false)?,
        "hide-turn" if partner.is_some() => book.hide_turn(key, partner.as_deref().unwrap())?,
        _ => return Ok(()),
    }
    println!("已隐藏。");
    Ok(())
}

fn pair(book: &Ledger, port: u16) -> Result<()> {
    let all = adapters::all();
    let mut prompt = String::new();
    for (idx, adapter) in all.iter().enumerate() {
        if idx > 0 {
            prompt.push_str("  ");
        }
        prompt.push_str(&format!("{} {}", idx + 1, adapter.display_name()));
    }
    prompt.push_str("  回车取消 > ");
    let choice = line(&prompt)?;
    let trimmed = choice.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let adapter = if let Ok(index) = trimmed.parse::<usize>()
        && (1..=all.len()).contains(&index)
    {
        all[index - 1]
    } else if let Some(found) = adapters::find(trimmed) {
        found
    } else {
        return Ok(());
    };
    let mode = if adapter.capture_modes().is_empty() {
        ""
    } else {
        match line("新入口回车只读，1 采集 Normal，2 采集 Private > ")?.trim() {
            "" => "",
            "1" => "normal",
            "2" => "private",
            _ => return Ok(()),
        }
    };
    let name = line("入口名可留空，已有同名入口沿用其权限 > ")?;
    let info = connect(
        book,
        adapter.id(),
        (!name.trim().is_empty()).then_some(name.trim()),
        port,
        mode,
    )?;
    println!(
        "配置目录 {}，采集范围 {}",
        quoted(&info["profile"]),
        quoted(&info["capture"])
    );
    println!(
        "仅将 {} 载入专用宿主。请勿分享 .token 文件或整个目录。",
        quoted(&info["files"])
    );
    Ok(())
}

pub fn launch(book: Ledger, port: u16, browser: bool) -> Result<()> {
    let models = Arc::new(Models::new(&book, None)?);
    let service = Service::start(&book, port, models)?;
    let port = service.port();
    let viewer = Viewer::start(&book, true, false, false)?;
    println!(
        "忆栖 EverNook    本机模式    127.0.0.1:{port}\n模型调用已关闭。关闭窗口将停止本次服务。"
    );
    if profiles(&book, port, true, true).is_err() {
        eprintln!("outbox_recovery_failed");
    }
    open(&viewer.url, browser);
    loop {
        let result = (|| -> Result<bool> {
            let choice = line(
                "\n1 记一条    2 接入宿主    3 检查与补投    4 打开观察台\n5 本机查找  6 隐藏原话    P 私密手记      0 退出\n请选择 > ",
            )?;
            match choice.trim().to_ascii_lowercase().as_str() {
                "0" => return Ok(false),
                "2" => pair(&book, port)?,
                "3" => println!("{}", quoted(&profiles(&book, port, true, false)?)),
                "4" => open(&viewer.url, browser),
                "5" => original(&book, false)?,
                "6" => original(&book, true)?,
                which @ ("1" | "p") => {
                    let privacy = if which == "p" { "private" } else { "normal" };
                    let text = line(if privacy == "private" {
                        "Private 仅供本机授权查看，输入私密手记 > "
                    } else {
                        "Normal 可供已配对宿主召回，输入手记 > "
                    })?;
                    if !text.trim().is_empty() {
                        let saved = owner(&book, "note", &json!({"text":text,"privacy":privacy}))?;
                        println!("已保存，原话 ID {}", saved["id"]);
                    }
                }
                _ => {}
            }
            Ok(true)
        })();
        match result {
            Ok(false) => break,
            Err(e) if e.0 == "end_of_input" => break,
            Err(e) => eprintln!("操作未完成，{e}"),
            _ => {}
        }
    }
    Ok(())
}
pub fn watch(book: Ledger, jobs: bool, no_open: bool) -> Result<()> {
    let viewer = Viewer::start(&book, false, false, jobs)?;
    println!("本机记忆观察页（Ctrl+C 退出）\n{}", viewer.url);
    if !no_open {
        open(&viewer.url, true);
    }
    service::wait_for_stop()
}
