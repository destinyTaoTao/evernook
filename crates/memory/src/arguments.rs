use evernook_storage::{Error, Result, identifier};
use serde_json::Value;

pub(crate) fn fields(args: &Value, required: &[&str], allowed: &[&str]) -> Result<()> {
    let map = args.as_object().ok_or("invalid_arguments")?;
    if required.iter().any(|field| !map.contains_key(*field))
        || map
            .keys()
            .any(|field| !(required.contains(&field.as_str()) || allowed.contains(&field.as_str())))
    {
        return Err("invalid_arguments".into());
    }
    Ok(())
}

pub(crate) fn string<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    args[key].as_str().ok_or_else(|| "invalid_arguments".into())
}

pub(crate) fn optional<'a>(args: &'a Value, key: &str) -> Result<Option<&'a str>> {
    if args[key].is_null() {
        return Ok(None);
    }
    Ok(Some(string(args, key)?))
}

pub(crate) fn key<'a>(args: &'a Value, name: &str) -> Result<&'a str> {
    let value = string(args, name).map_err(|_| Error::from("invalid_identifier"))?;
    identifier(value)?;
    Ok(value)
}

pub(crate) fn boolean(args: &Value, name: &str, default: bool) -> Result<bool> {
    args.get(name).map_or(Ok(default), |v| {
        v.as_bool().ok_or_else(|| "invalid_arguments".into())
    })
}

pub(crate) fn topic(value: &str) -> Result<()> {
    if !crate::TOPICS.contains(&value) {
        return Err("invalid_topic".into());
    }
    Ok(())
}

pub(crate) fn ceiling(value: i64) -> Result<()> {
    if !(0..=1).contains(&value) {
        return Err("invalid_privacy".into());
    }
    Ok(())
}
