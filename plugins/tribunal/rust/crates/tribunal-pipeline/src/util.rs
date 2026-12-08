//! Small helpers the reviewer, the re-review and the corpus reader share.

/// The build that writes a run: `rust-` and a hash of the workspace's
/// sources (`build.rs`).
pub const ENGINE_VERSION: &str = env!("TRIBUNAL_ENGINE_VERSION");

/// Runs every future at once and returns the outputs in order.
pub async fn join_all<F: std::future::Future>(futs: impl IntoIterator<Item = F>) -> Vec<F::Output> {
    let mut set: Vec<_> = futs.into_iter().map(Box::pin).collect();
    let mut out: Vec<Option<F::Output>> = (0..set.len()).map(|_| None).collect();
    let mut pending: Vec<usize> = (0..set.len()).collect();
    std::future::poll_fn(|cx| {
        pending.retain(|&i| match set[i].as_mut().poll(cx) {
            std::task::Poll::Ready(v) => {
                out[i] = Some(v);
                false
            }
            std::task::Poll::Pending => true,
        });
        if pending.is_empty() {
            std::task::Poll::Ready(())
        } else {
            std::task::Poll::Pending
        }
    })
    .await;
    out.into_iter()
        .map(|o| o.expect("every future completed"))
        .collect()
}

/// The two paths a `diff --git` header names, unquoted or in git's quoted
/// form (`"a/caf\303\251.py"`), without their `a/` and `b/` prefixes.
pub fn header_paths(line: &str) -> Vec<String> {
    let rest = line.trim_end().trim_start_matches("diff --git ");
    if rest.starts_with('"') || rest.ends_with('"') {
        let mut paths = Vec::new();
        let mut chars = rest.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '"' {
                let mut bytes = Vec::new();
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' => match chars.next() {
                            Some(d @ '0'..='7') => {
                                let mut v = d.to_digit(8).unwrap_or(0);
                                for _ in 0..2 {
                                    if let Some(e) = chars.peek().and_then(|e| e.to_digit(8)) {
                                        v = v * 8 + e;
                                        chars.next();
                                    }
                                }
                                bytes.push(u8::try_from(v).unwrap_or(b'?'));
                            }
                            Some('t') => bytes.push(b'\t'),
                            Some('n') => bytes.push(b'\n'),
                            Some(o) => bytes.extend(o.to_string().as_bytes()),
                            None => {}
                        },
                        o => bytes.extend(o.to_string().as_bytes()),
                    }
                }
                paths.push(String::from_utf8_lossy(&bytes).into_owned());
            } else if c != ' ' {
                let mut word = c.to_string();
                while let Some(&n) = chars.peek() {
                    if n == ' ' {
                        break;
                    }
                    word.push(n);
                    chars.next();
                }
                paths.push(word);
            }
        }
        return paths
            .into_iter()
            .map(|p| p.get(2..).unwrap_or("").to_owned())
            .collect();
    }
    let rest = rest.strip_prefix("a/").unwrap_or(rest);
    vec![
        rest.split(" b/").next().unwrap_or("").to_owned(),
        rest.rsplit(" b/").next().unwrap_or("").to_owned(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_paths_read_plain_and_quoted_headers() {
        assert_eq!(
            header_paths("diff --git a/src/x.py b/src/x.py\n"),
            vec!["src/x.py", "src/x.py"]
        );
        assert_eq!(
            header_paths("diff --git \"a/caf\\303\\251.py\" \"b/caf\\303\\251.py\"\n"),
            vec!["caf\u{e9}.py", "caf\u{e9}.py"]
        );
        assert_eq!(
            header_paths("diff --git a/old.py b/new.py"),
            vec!["old.py", "new.py"]
        );
    }
}
