use evernook_memory::{self as memory, owner};
use evernook_storage::{Error, Ledger, Result, backup, restore};
use serde_json::{Value, json};
use std::{
    io::{self, IsTerminal, Write},
    path::Path,
};
use zeroize::Zeroizing;

pub fn trusted() -> Result<()> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err("trusted_terminal_required".into());
    }
    Ok(())
}

pub fn line(prompt: &str) -> Result<String> {
    print!("{prompt}");
    io::stdout().flush()?;
    let mut s = String::new();
    if io::stdin().read_line(&mut s)? == 0 {
        return Err("end_of_input".into());
    }
    Ok(s.trim_end_matches(['\r', '\n']).to_owned())
}

/// Do not let control, direction overrides or untrusted proposal text act on the terminal.
pub fn quoted(v: &Value) -> String {
    v.to_string()
        .chars()
        .map(|ch| match ch {
            '\u{7f}'..='\u{9f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => {
                format!("\\u{:04x}", ch as u32)
            }
            _ => ch.to_string(),
        })
        .collect()
}

pub fn decide(book: &Ledger, key: &str) -> Result<Value> {
    trusted()?;
    let proposal = owner(book, "proposal", &json!({"id":key}))?;
    println!("{}", quoted(&proposal));
    let answer = line(&format!("输入 approve {key} 或 reject {key} > "))?;
    let accept = if answer.trim() == format!("approve {key}") {
        true
    } else if answer.trim() == format!("reject {key}") {
        false
    } else {
        return Err("confirmation_required".into());
    };
    owner(book, "owner_decide", &json!({"id":key,"accept":accept}))?;
    Ok(json!({"id":key,"status":if accept{"approve"}else{"reject"}}))
}

pub fn inbox(book: &Ledger) -> Result<Value> {
    trusted()?;
    let mut counts = json!({"approved":0,"rejected":0,"skipped":0});
    let pending = owner(book, "pending_ids", &json!({}))?;
    for key in pending.as_array().ok_or("invalid_request")? {
        let proposal = match owner(book, "proposal", &json!({"id":key})) {
            Ok(p) => p,
            Err(e) if e.0 == "proposal_unavailable" => {
                counts["skipped"] = json!(counts["skipped"].as_u64().unwrap() + 1);
                continue;
            }
            Err(e) => return Err(e),
        };
        println!("{}", quoted(&proposal));
        let accept = loop {
            match line("同意 y / 拒绝 n / 跳过 Enter / 退出 q > ") {
                Ok(s) => match s.trim().to_ascii_lowercase().as_str() {
                    "y" => break Some(true),
                    "n" => break Some(false),
                    "" => break None,
                    "q" => return Ok(counts),
                    _ => continue,
                },
                Err(e) if e.0 == "end_of_input" => return Ok(counts),
                Err(e) => return Err(e),
            }
        };
        let name = if let Some(accept) = accept {
            owner(book, "owner_decide", &json!({"id":key,"accept":accept}))?;
            if accept { "approved" } else { "rejected" }
        } else {
            "skipped"
        };
        counts[name] = json!(counts[name].as_u64().unwrap() + 1);
    }
    Ok(counts)
}

fn passphrase(confirm: bool) -> Result<Zeroizing<String>> {
    let first = Zeroizing::new(rpassword::prompt_password("请输入口令 > ")?);
    if confirm && first != Zeroizing::new(rpassword::prompt_password("请再次输入口令 > ")?) {
        return Err(Error::from("passphrase_mismatch"));
    }
    Ok(first)
}
pub fn snapshot(op: &str, root: &Path, file: &Path) -> Result<Value> {
    trusted()?;
    if op == "backup" {
        let book = Ledger::open(root)?;
        memory::flush_heat(&book)?;
        backup(&book, file, &passphrase(true)?)?;
        Ok(json!({"snapshot":file}))
    } else {
        Ok(json!({"root":restore(file,root,&passphrase(false)?)?.root}))
    }
}
pub fn vault(book: &Ledger, key: Option<&str>) -> Result<()> {
    trusted()?;
    if let Some(key) = key {
        let secret = Zeroizing::new(book.reveal(key, &passphrase(false)?)?);
        println!("{}", quoted(&json!(&*secret)));
        Ok(())
    } else {
        book.init_vault(&passphrase(true)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn untrusted_proposals_cannot_clear_or_reorient_the_prompt() {
        let safe = quoted(&json!("\x1b[2J\u{202e}确认\u{0085}"));
        assert_eq!(safe, r#""\u001b[2J\u202e确认\u0085""#);
    }
}
