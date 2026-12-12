//! What is left of the port of `skills/review-pr/scripts/import-adjacency.mjs`:
//! Node's `path.posix` functions and the source-extension check, which
//! `ts_scan` and the pre-existing label use.

use tribunal_core::lang::typescript::TYPESCRIPT;

// ---------------------------------------------------------------------------
// path.posix

/// Node's `normalizeString` for `/`, as `path.posix.normalize` calls it.
/// Works on bytes: every byte it compares is ASCII, and the UTF-16 lengths
/// Node compares lead to the same branch (a segment ending in `..` with
/// length 2 is `..` either way).
fn normalize_string(path: &str, allow_above_root: bool) -> String {
    let p = path.as_bytes();
    let mut res: Vec<u8> = Vec::new();
    let mut last_segment_length: usize = 0;
    let mut last_slash: isize = -1;
    let mut dots: i32 = 0;
    let mut code: u8 = 0;
    let mut i: usize = 0;
    while i <= p.len() {
        if i < p.len() {
            code = p[i];
        } else if code == b'/' {
            break;
        } else {
            code = b'/';
        }
        if code == b'/' {
            if last_slash == i as isize - 1 || dots == 1 {
                // no-op
            } else if dots == 2 {
                let mut handled = false;
                if res.len() < 2
                    || last_segment_length != 2
                    || res[res.len() - 1] != b'.'
                    || res[res.len() - 2] != b'.'
                {
                    if res.len() > 2 {
                        match res.iter().rposition(|&b| b == b'/') {
                            None => {
                                res.clear();
                                last_segment_length = 0;
                            }
                            Some(idx) => {
                                res.truncate(idx);
                                let slash = res
                                    .iter()
                                    .rposition(|&b| b == b'/')
                                    .map_or(-1, |x| x as isize);
                                last_segment_length = (res.len() as isize - 1 - slash) as usize;
                            }
                        }
                        handled = true;
                    } else if !res.is_empty() {
                        res.clear();
                        last_segment_length = 0;
                        handled = true;
                    }
                }
                if !handled && allow_above_root {
                    if res.is_empty() {
                        res.extend_from_slice(b"..");
                    } else {
                        res.extend_from_slice(b"/..");
                    }
                    last_segment_length = 2;
                }
            } else {
                let seg = &p[(last_slash + 1) as usize..i];
                if !res.is_empty() {
                    res.push(b'/');
                }
                res.extend_from_slice(seg);
                last_segment_length = (i as isize - last_slash - 1) as usize;
            }
            last_slash = i as isize;
            dots = 0;
        } else if code == b'.' && dots != -1 {
            dots += 1;
        } else {
            dots = -1;
        }
        i += 1;
    }
    String::from_utf8(res).expect("cut at ASCII bytes only")
}

/// `path.posix.normalize`.
pub fn posix_normalize(path: &str) -> String {
    if path.is_empty() {
        return ".".to_owned();
    }
    let absolute = path.starts_with('/');
    let trailing = path.ends_with('/');
    let mut out = normalize_string(path, !absolute);
    if out.is_empty() {
        if absolute {
            return "/".to_owned();
        }
        return if trailing { "./" } else { "." }.to_owned();
    }
    if trailing {
        out.push('/');
    }
    if absolute {
        format!("/{out}")
    } else {
        out
    }
}

/// `path.posix.join`.
pub fn posix_join(parts: &[&str]) -> String {
    let joined: Vec<&str> = parts.iter().copied().filter(|p| !p.is_empty()).collect();
    if joined.is_empty() {
        return ".".to_owned();
    }
    posix_normalize(&joined.join("/"))
}

/// `path.posix.dirname`.
pub fn posix_dirname(path: &str) -> String {
    let p = path.as_bytes();
    if p.is_empty() {
        return ".".to_owned();
    }
    let has_root = p[0] == b'/';
    let mut end: Option<usize> = None;
    let mut matched_slash = true;
    let mut i = p.len() - 1;
    while i >= 1 {
        if p[i] == b'/' {
            if !matched_slash {
                end = Some(i);
                break;
            }
        } else {
            matched_slash = false;
        }
        i -= 1;
    }
    match end {
        None => if has_root { "/" } else { "." }.to_owned(),
        Some(1) if has_root => "//".to_owned(),
        Some(e) => path[..e].to_owned(),
    }
}

// ---------------------------------------------------------------------------
// The import scan

/// The SOURCE_RE extension the path ends with, if any.
pub fn source_ext(p: &str) -> Option<&'static str> {
    TYPESCRIPT.source_ext(p)
}

// ---------------------------------------------------------------------------
// computeAdjacency
