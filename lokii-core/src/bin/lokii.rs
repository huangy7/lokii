//! `lokii` 命令行：向正在运行的 Lokii App 查询实时索引，或经 `lokii://` 协议唤醒窗口定位条目。

use std::collections::HashSet;
use std::io::{BufRead, BufReader, BufWriter, ErrorKind, Write};
use std::os::unix::net::UnixStream;
use std::process::{exit, Command};
use std::time::Duration;

use lokii_core::indexer::FileEntry;
use lokii_core::query_server::{socket_path, Request, Response};
use lokii_core::search::{CaseSensitivity, SearchMode, SearchSort};

const SEARCH_USAGE: &str = "usage: lokii search [--json | --alfred] [--online-only] [--match-path | -p] [--mode auto|substring|wildcard|regex|fuzzy] [--limit N] [--] <query...>";
const OPEN_USAGE: &str = "usage: lokii open [--window standard|floating] [--select <path>] [--mode auto|substring|wildcard|regex|fuzzy] [--case auto|sensitive|insensitive] [--match-path | -p] [--sort relevance|size_desc|size_asc|modified_desc|modified_asc|created_desc|created_asc] [--] [query...]";
const USAGE: &str = "usage:\n  lokii search [--json | --alfred] [--online-only] [--match-path | -p] [--mode auto|substring|wildcard|regex|fuzzy] [--limit N] [--] <query...>\n  lokii open [--window standard|floating] [--select <path>] [--mode auto|substring|wildcard|regex|fuzzy] [--case auto|sensitive|insensitive] [--match-path | -p] [--sort relevance|size_desc|size_asc|modified_desc|modified_asc|created_desc|created_asc] [--] [query...]";

// App 卡住（索引写锁排队等）时不让 Alfred / 脚本永久挂起
const IO_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    Lines,
    Json,
    Alfred,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WindowTarget {
    Standard,
    Floating,
}

impl WindowTarget {
    fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Floating => "floating",
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct OpenArgs {
    q: Option<String>,
    select: Option<String>,
    window: Option<WindowTarget>,
    mode: Option<SearchMode>,
    case_sensitivity: Option<CaseSensitivity>,
    match_path: Option<bool>,
    sort: Option<SearchSort>,
}

#[derive(Debug, PartialEq, Eq)]
enum OpenAction {
    Help,
    Open(OpenArgs),
}

fn main() {
    // args_os + lossy：非 UTF-8 文件名（如 `lokii search *`）不应让进程 panic
    let mut args = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned());
    match args.next().as_deref() {
        Some("--help" | "-h") => println!("{USAGE}"),
        Some("search") => run_search(args),
        Some("open") => run_open(args),
        _ => fail(USAGE, 64),
    }
}

fn run_search(mut args: impl Iterator<Item = String>) {
    let mut format = Format::Lines;
    let mut online_only = false;
    let mut match_path = false;
    let mut mode = None;
    let mut limit = None;
    let mut words = Vec::new();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => {
                println!("{SEARCH_USAGE}");
                return;
            }
            "--json" => format = Format::Json,
            "--alfred" => format = Format::Alfred,
            "--online-only" => online_only = true,
            "--match-path" | "-p" => match_path = true,
            "--mode" => {
                let value = args.next().unwrap_or_default();
                mode = Some(
                    serde_json::from_value::<SearchMode>(value.into())
                        .unwrap_or_else(|_| fail(SEARCH_USAGE, 64)),
                );
            }
            "--limit" => {
                limit = Some(
                    args.next()
                        .and_then(|v| v.parse().ok())
                        .unwrap_or_else(|| fail(SEARCH_USAGE, 64)),
                );
            }
            "--" => {
                words.extend(args);
                break;
            }
            // 拼错的选项不能静默当查询词；要搜以 - 开头的词用 `--` 分隔
            _ if arg.starts_with('-') => fail(SEARCH_USAGE, 64),
            _ => words.push(arg),
        }
    }
    if words.is_empty() {
        fail(SEARCH_USAGE, 64);
    }

    let request = Request {
        q: words.join(" "),
        mode,
        limit,
        case_sensitivity: None,
        include_offline: online_only.then_some(false),
        sort: None,
        match_path: match_path.then_some(true),
    };
    let response = query(&request).unwrap_or_else(|e| {
        fail(
            &format!("lokii: cannot reach Lokii ({e}); make sure the Lokii app is running"),
            2,
        )
    });
    if let Some(error) = response.error.as_deref() {
        fail(&format!("lokii: {error}"), 1);
    }
    // 零命中时说明命中的排除规则；写到标准错误，不污染管道与 JSON 输出
    if let Some(hint) = response
        .hint
        .as_deref()
        .filter(|_| response.results.is_empty())
    {
        eprintln!("lokii: no results; the path is excluded by index rule '{hint}'");
    }

    let mut out = BufWriter::new(std::io::stdout().lock());
    let written = match format {
        Format::Lines => response
            .results
            .iter()
            .try_for_each(|e| writeln!(out, "{}", e.path)),
        Format::Json => writeln!(out, "{}", serde_json::to_string(&response.results).unwrap()),
        Format::Alfred => {
            let offline_set: HashSet<usize> = response.offline_indices.iter().copied().collect();
            let items: Vec<_> = response
                .results
                .iter()
                .enumerate()
                .map(|(idx, entry)| {
                    let is_offline = offline_set.contains(&idx);
                    let display_name = response.display_names.get(&idx).map(String::as_str);
                    build_alfred_item(entry, display_name, &request, is_offline)
                })
                .collect();
            writeln!(out, "{}", serde_json::json!({ "items": items }))
        }
    };
    // EPIPE（如 `| head`）属正常截断；其余写错误（磁盘满等）不能带着截断输出以 0 退出
    if let Err(e) = written.and_then(|_| out.flush()) {
        if e.kind() != ErrorKind::BrokenPipe {
            fail(&format!("lokii: write failed: {e}"), 1);
        }
    }
}

fn run_open(args: impl Iterator<Item = String>) {
    let parsed = match parse_open_args(args).unwrap_or_else(|msg| fail(&msg, 64)) {
        OpenAction::Help => {
            println!("{OPEN_USAGE}");
            return;
        }
        OpenAction::Open(parsed) => parsed,
    };
    let url = build_open_url(&parsed);
    let status = Command::new("/usr/bin/open")
        .arg(&url)
        .status()
        .unwrap_or_else(|e| fail(&format!("lokii: failed to invoke open: {e}"), 1));
    if !status.success() {
        fail(&format!("lokii: open exited with status {status}"), 1);
    }
}

fn parse_open_args(mut args: impl Iterator<Item = String>) -> Result<OpenAction, String> {
    let mut parsed = OpenArgs::default();
    let mut words = Vec::new();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => return Ok(OpenAction::Help),
            "--window" => {
                let value = args.next().ok_or_else(|| OPEN_USAGE.to_string())?;
                parsed.window = Some(match value.as_str() {
                    "standard" => WindowTarget::Standard,
                    "floating" | "floating_bar" => WindowTarget::Floating,
                    _ => return Err(OPEN_USAGE.to_string()),
                });
            }
            "--select" => {
                let value = args.next().ok_or_else(|| OPEN_USAGE.to_string())?;
                if value.trim().is_empty() {
                    return Err(OPEN_USAGE.to_string());
                }
                parsed.select = Some(value);
            }
            "--mode" => {
                let value = args.next().ok_or_else(|| OPEN_USAGE.to_string())?;
                let mode = serde_json::from_value::<SearchMode>(value.into())
                    .map_err(|_| OPEN_USAGE.to_string())?;
                parsed.mode = Some(mode);
            }
            "--case" => {
                let value = args.next().ok_or_else(|| OPEN_USAGE.to_string())?;
                let cs = serde_json::from_value::<CaseSensitivity>(value.into())
                    .map_err(|_| OPEN_USAGE.to_string())?;
                parsed.case_sensitivity = Some(cs);
            }
            "--match-path" | "-p" => parsed.match_path = Some(true),
            "--sort" => {
                let value = args.next().ok_or_else(|| OPEN_USAGE.to_string())?;
                let sort = serde_json::from_value::<SearchSort>(value.into())
                    .map_err(|_| OPEN_USAGE.to_string())?;
                parsed.sort = Some(sort);
            }
            "--" => {
                words.extend(args);
                break;
            }
            _ if arg.starts_with('-') => return Err(OPEN_USAGE.to_string()),
            _ => words.push(arg),
        }
    }
    if !words.is_empty() {
        parsed.q = Some(words.join(" "));
    }
    Ok(OpenAction::Open(parsed))
}

fn build_alfred_item(
    entry: &FileEntry,
    display_name: Option<&str>,
    request: &Request,
    is_offline: bool,
) -> serde_json::Value {
    let subtitle = if is_offline {
        format!("[Offline] {}", entry.path)
    } else {
        entry.path.clone()
    };
    let title = match display_name {
        Some(dn) => format!("{dn} ({})", entry.name),
        None => entry.name.clone(),
    };
    let open_args = OpenArgs {
        q: Some(request.q.clone()),
        select: Some(entry.path.clone()),
        window: Some(WindowTarget::Standard),
        mode: request.mode.filter(|&m| m != SearchMode::Auto),
        case_sensitivity: request
            .case_sensitivity
            .filter(|&c| c != CaseSensitivity::Auto),
        match_path: request.match_path.filter(|&v| v),
        sort: request.sort.filter(|&s| s != SearchSort::Relevance),
    };
    let mut item = serde_json::json!({
        "uid": entry.path,
        "type": "file",
        "title": title,
        "subtitle": subtitle,
        "arg": entry.path,
        // Alfred 勾选"过滤结果"时按此字段二次匹配；title 只有文件名，路径/fuzzy 查询会被滤空
        "match": request.q,
        "variables": {
            "lokii_url": build_open_url(&open_args),
        },
    });
    if !is_offline {
        item["icon"] = serde_json::json!({ "type": "fileicon", "path": entry.path });
    }
    item
}

fn percent_encode_query_value(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(value.len());
    for &b in value.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
    out
}

fn enum_wire_name<T: serde::Serialize>(value: &T) -> Option<String> {
    match serde_json::to_value(value).ok()? {
        serde_json::Value::String(s) => Some(s),
        _ => None,
    }
}

fn build_open_url(args: &OpenArgs) -> String {
    let mut params = Vec::new();
    if let Some(q) = args.q.as_deref().filter(|s| !s.is_empty()) {
        params.push(format!("q={}", percent_encode_query_value(q)));
    }
    if let Some(select) = args.select.as_deref().filter(|s| !s.is_empty()) {
        params.push(format!("select={}", percent_encode_query_value(select)));
    }
    if let Some(window) = args.window {
        params.push(format!("window={}", window.as_str()));
    }
    if let Some(mode) = args.mode.as_ref().and_then(enum_wire_name) {
        params.push(format!("mode={mode}"));
    }
    if let Some(cs) = args.case_sensitivity.as_ref().and_then(enum_wire_name) {
        params.push(format!("case={cs}"));
    }
    if let Some(match_path) = args.match_path {
        params.push(format!("match_path={}", if match_path { "1" } else { "0" }));
    }
    if let Some(sort) = args.sort.as_ref().and_then(enum_wire_name) {
        params.push(format!("sort={sort}"));
    }
    if params.is_empty() {
        "lokii://search".to_string()
    } else {
        format!("lokii://search?{}", params.join("&"))
    }
}

fn query(request: &Request) -> std::io::Result<Response> {
    let mut stream = UnixStream::connect(socket_path())?;
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    let mut line = serde_json::to_vec(request)?;
    line.push(b'\n');
    stream.write_all(&line)?;
    let mut reply = String::new();
    BufReader::new(&stream).read_line(&mut reply)?;
    Ok(serde_json::from_str(&reply)?)
}

fn fail(message: &str, code: i32) -> ! {
    eprintln!("{message}");
    exit(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vec_args(items: &[&str]) -> impl Iterator<Item = String> {
        items.iter().map(|s| (*s).to_string()).collect::<Vec<_>>().into_iter()
    }

    #[test]
    fn percent_encodes_reserved_and_utf8_bytes() {
        assert_eq!(percent_encode_query_value("abc-_.~123"), "abc-_.~123");
        assert_eq!(
            percent_encode_query_value("a b/c?d&e=f#g%h+i"),
            "a%20b%2Fc%3Fd%26e%3Df%23g%25h%2Bi"
        );
        assert_eq!(
            percent_encode_query_value("开发规范"),
            "%E5%BC%80%E5%8F%91%E8%A7%84%E8%8C%83"
        );
    }

    #[test]
    fn builds_open_url_combinations() {
        assert_eq!(build_open_url(&OpenArgs::default()), "lokii://search");

        let window_only = OpenArgs {
            window: Some(WindowTarget::Standard),
            ..Default::default()
        };
        assert_eq!(build_open_url(&window_only), "lokii://search?window=standard");

        let select_only = OpenArgs {
            select: Some("/Users/me/My Docs/report.pdf".to_string()),
            ..Default::default()
        };
        assert_eq!(
            build_open_url(&select_only),
            "lokii://search?select=%2FUsers%2Fme%2FMy%20Docs%2Freport.pdf"
        );

        let full = OpenArgs {
            q: Some("开发规范".to_string()),
            select: Some("/docs/开发规范.md".to_string()),
            window: Some(WindowTarget::Floating),
            mode: Some(SearchMode::Fuzzy),
            case_sensitivity: Some(CaseSensitivity::Sensitive),
            match_path: Some(true),
            sort: Some(SearchSort::SizeDesc),
        };
        assert_eq!(
            build_open_url(&full),
            "lokii://search?q=%E5%BC%80%E5%8F%91%E8%A7%84%E8%8C%83&select=%2Fdocs%2F%E5%BC%80%E5%8F%91%E8%A7%84%E8%8C%83.md&window=floating&mode=fuzzy&case=sensitive&match_path=1&sort=size_desc"
        );
    }

    #[test]
    fn parses_open_args_and_rejects_invalid_flags() {
        let parsed = parse_open_args(vec_args(&[
            "--window",
            "standard",
            "--select",
            "/tmp/a b.txt",
            "--mode",
            "fuzzy",
            "--case",
            "insensitive",
            "-p",
            "--sort",
            "modified_desc",
            "--",
            "-dash",
            "query",
        ]))
        .unwrap();
        assert_eq!(
            parsed,
            OpenAction::Open(OpenArgs {
                q: Some("-dash query".to_string()),
                select: Some("/tmp/a b.txt".to_string()),
                window: Some(WindowTarget::Standard),
                mode: Some(SearchMode::Fuzzy),
                case_sensitivity: Some(CaseSensitivity::Insensitive),
                match_path: Some(true),
                sort: Some(SearchSort::ModifiedDesc),
            })
        );

        assert_eq!(
            parse_open_args(vec_args(&[])).unwrap(),
            OpenAction::Open(OpenArgs::default())
        );
        assert_eq!(
            parse_open_args(vec_args(&["--help"])).unwrap(),
            OpenAction::Help
        );
        assert_eq!(parse_open_args(vec_args(&["-h"])).unwrap(), OpenAction::Help);
        assert_eq!(
            parse_open_args(vec_args(&["--", "--help"])).unwrap(),
            OpenAction::Open(OpenArgs {
                q: Some("--help".to_string()),
                ..Default::default()
            })
        );
        assert!(parse_open_args(vec_args(&["--window", "popup"])).is_err());
        assert!(parse_open_args(vec_args(&["--mode", "standard"])).is_err());
        assert!(parse_open_args(vec_args(&["--sort", "invalid"])).is_err());
        assert!(parse_open_args(vec_args(&["--select", ""])).is_err());
        assert!(parse_open_args(vec_args(&["--unknown"])).is_err());
    }

    #[test]
    fn alfred_item_preserves_legacy_fields_and_adds_lokii_url_variable() {
        let entry = FileEntry {
            name: "WeChat.app".to_string(),
            path: "/Applications/WeChat.app".to_string(),
            is_dir: true,
            size: 0,
            modified: 1_700_000_000,
            created_at: 0,
            extension: "app".to_string(),
        };
        let request = Request {
            q: "微信".to_string(),
            mode: Some(SearchMode::Fuzzy),
            limit: None,
            case_sensitivity: None,
            include_offline: None,
            sort: None,
            match_path: Some(true),
        };

        let item = build_alfred_item(&entry, Some("微信"), &request, false);
        assert_eq!(item["uid"], "/Applications/WeChat.app");
        assert_eq!(item["type"], "file");
        assert_eq!(item["title"], "微信 (WeChat.app)");
        assert_eq!(item["subtitle"], "/Applications/WeChat.app");
        assert_eq!(item["arg"], "/Applications/WeChat.app");
        assert_eq!(item["match"], "微信");
        assert_eq!(item["icon"]["type"], "fileicon");
        assert_eq!(
            item["variables"]["lokii_url"],
            "lokii://search?q=%E5%BE%AE%E4%BF%A1&select=%2FApplications%2FWeChat.app&window=standard&mode=fuzzy&match_path=1"
        );

        let offline_item = build_alfred_item(&entry, None, &request, true);
        assert_eq!(offline_item["subtitle"], "[Offline] /Applications/WeChat.app");
        assert!(offline_item.get("icon").is_none());
        assert!(offline_item["variables"]["lokii_url"].is_string());
    }
}
