//! Skip obvious secret dumps (.env pastes, PEM keys) without over-filtering.

/// True when a message looks like a dumped env file or a raw private key.
pub fn looks_like_secret_dump(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.contains("-----BEGIN")
        && (trimmed.contains("PRIVATE KEY") || trimmed.contains("RSA PRIVATE"))
    {
        return true;
    }
    let lines: Vec<&str> = trimmed
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect();
    if lines.len() < 8 {
        return false;
    }
    let kv = lines
        .iter()
        .filter(|l| looks_like_env_assignment(l))
        .count();
    // A pasted .env is mostly KEY=value lines. Ordinary prompts mentioning one
    // KEY=value don't trip this.
    kv * 100 / lines.len() >= 70
}

fn looks_like_env_assignment(line: &str) -> bool {
    let Some((key, _)) = line.split_once('=') else {
        return false;
    };
    let key = key.trim().trim_start_matches("export ");
    !key.is_empty()
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
        && key.chars().any(|c| c.is_ascii_alphabetic())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_dump_is_skipped_prompt_is_kept() {
        let dump = "\
API_KEY=sk-aaaaaaaaaaaaaaaa
DATABASE_URL=postgres://x
AWS_SECRET_ACCESS_KEY=wJalr
REDIS_URL=redis://localhost
OPENAI_API_KEY=sk-bbbb
STRIPE_SECRET=sk_live_xxx
GITHUB_TOKEN=ghp_xxx
ANTHROPIC_API_KEY=sk-ant-xxx
";
        assert!(looks_like_secret_dump(dump));
        assert!(!looks_like_secret_dump(
            "Please rotate the API_KEY=foo in .env and keep going with the refactor."
        ));
        assert!(!looks_like_secret_dump("how do I read dotenv files?"));
        assert!(looks_like_secret_dump(
            "-----BEGIN PRIVATE KEY-----\nMIIE\n-----END PRIVATE KEY-----"
        ));
    }
}
