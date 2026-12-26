//! `lokii` 命令行：向正在运行的 Lokii App 查询实时索引，或经 `lokii://` 协议唤醒窗口定位条目。

use std::collections::HashSet;
use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, ErrorKind, Write};
use std::os::unix::net::UnixStream;
use std::path::{Component, Path, PathBuf};
use std::process::{exit, Command};
use std::time::Duration;

use lokii_core::indexer::FileEntry;
use lokii_core::query_server::{socket_path, Request, Response, StreamFrame};
use lokii_core::search::{CaseSensitivity, QuerySort, SearchMode, SearchSort};

const IO_BUF_CAPACITY: usize = 64 * 1024;
const IO_TIMEOUT: Duration = Duration::from_secs(5);
const STREAM_READ_TIMEOUT: Duration = Duration::from_secs(30);

const SEARCH_USAGE: &str = "usage: lokii search [OPTIONS] [--] [query...]\n\noptions:\n  --in <dir>                Restrict search scope to directory (resolves relative to cwd)\n  -n, --limit <N>           Maximum items per page (1..=10000; default uses app config)\n  --cursor <token>          Pagination cursor returned by previous query\n  --sort <kind>             relevance | path_asc | size_desc | size_asc |\n                            modified_desc | modified_asc | created_desc | created_asc\n  --case <policy>           auto | sensitive | insensitive\n  --mode <mode>             auto | substring | wildcard | regex | fuzzy\n  -p, --match-path          Match against full path\n  --online-only             Exclude disconnected external/network volume caches\n  --all                     Stream full matches (default limit 1000000; pass --max-results 0 for all)\n  --max-results <N>         Safety cap for --all (0 = unlimited)\n  --count                   Print total matching entry count only\n  -o, --output <file>       Stream results to file instead of stdout\n  -0, --print0              Delimit lines format with NUL bytes (for xargs -0)\n  --json                    JSON array output (streamed incrementally with --all)\n  --jsonl                   Newline-delimited JSON output\n  --alfred                  Alfred Script Filter JSON output\n  --format <fmt>            lines | json | jsonl | envelope | alfred\n  -h, --help                Print help message and exit";
const OPEN_USAGE: &str = "usage: lokii open [--window standard|floating] [--select <path>] [--mode auto|substring|wildcard|regex|fuzzy] [--case auto|sensitive|insensitive] [--match-path | -p] [--sort relevance|size_desc|size_asc|modified_desc|modified_asc|created_desc|created_asc] [--] [query...]";
const USAGE: &str = "usage:\n  lokii search [OPTIONS] [--] [query...]\n  lokii open [--window standard|floating] [--select <path>] [--mode auto|substring|wildcard|regex|fuzzy] [--case auto|sensitive|insensitive] [--match-path | -p] [--sort relevance|size_desc|size_asc|modified_desc|modified_asc|created_desc|created_asc] [--] [query...]\n\nRun `lokii search --help` or `lokii open --help` for full option details.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    Lines,
    Json,
    Jsonl,
    Envelope,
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

#[derive(Debug, PartialEq, Eq)]
enum SearchCliAction {
    Help,
    Run(ParsedSearchArgs),
}

#[derive(Debug, PartialEq, Eq)]
struct ParsedSearchArgs {
    query: String,
    mode: Option<SearchMode>,
    limit: Option<usize>,
    case_sensitivity: Option<CaseSensitivity>,
    online_only: bool,
    match_path: bool,
    sort: Option<QuerySort>,
    scope_raw: Option<String>,
    cursor: Option<String>,
    all: bool,
    max_results: Option<usize>,
    count_only: bool,
    output: Option<PathBuf>,
    print0: bool,
    format: Format,
}

enum OutputSink<'a> {
    Stdout(BufWriter<io::StdoutLock<'a>>),
    File {
        writer: BufWriter<File>,
        path: PathBuf,
    },
}

impl<'a> OutputSink<'a> {
    fn open(output: Option<&Path>, stdout: &'a io::Stdout) -> io::Result<Self> {
        match output {
            Some(path) => {
                let file = File::create(path)?;
                Ok(Self::File {
                    writer: BufWriter::with_capacity(IO_BUF_CAPACITY, file),
                    path: path.to_path_buf(),
                })
            }
            None => Ok(Self::Stdout(BufWriter::with_capacity(
                IO_BUF_CAPACITY,
                stdout.lock(),
            ))),
        }
    }

    fn is_stdout(&self) -> bool {
        matches!(self, Self::Stdout(_))
    }

    fn file_path(&self) -> Option<&Path> {
        match self {
            Self::File { path, .. } => Some(path.as_path()),
            Self::Stdout(_) => None,
        }
    }

    fn as_write(&mut self) -> &mut dyn Write {
        match self {
            Self::Stdout(w) => w,
            Self::File { writer, .. } => writer,
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Stdout(w) => w.flush(),
            Self::File { writer, .. } => writer.flush(),
        }
    }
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

fn run_search(args: impl Iterator<Item = String>) {
    let cwd = std::env::current_dir().unwrap_or_else(|e| {
        fail(&format!("lokii: cannot determine working directory: {e}"), 1)
    });
    let home = std::env::var_os("HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(dirs::home_dir);

    let parsed = match parse_search_args(args) {
        Ok(SearchCliAction::Help) => {
            println!("{SEARCH_USAGE}");
            return;
        }
        Ok(SearchCliAction::Run(parsed)) => parsed,
        Err(msg) => fail(&msg, 64),
    };

    let scope = match parsed.scope_raw.as_deref() {
        Some(raw) => match resolve_scope_dir(raw, &cwd, home.as_deref()) {
            Ok(resolved) => Some(resolved),
            Err(msg) => fail(&format!("lokii: invalid --in directory: {msg}"), 64),
        },
        None => None,
    };

    let request = Request {
        q: parsed.query.clone(),
        mode: parsed.mode,
        limit: parsed.limit,
        case_sensitivity: parsed.case_sensitivity,
        include_offline: parsed.online_only.then_some(false),
        sort: parsed.sort,
        match_path: parsed.match_path.then_some(true),
        scope,
        cursor: parsed.cursor.clone(),
        stream: parsed.all,
        count_only: parsed.count_only,
        max_results: parsed.max_results,
    };

    if parsed.all {
        run_stream_search(&parsed, &request);
        return;
    }

    let response = query(&request).unwrap_or_else(|e| {
        fail(
            &format!("lokii: cannot reach Lokii ({e}); make sure the Lokii app is running"),
            2,
        )
    });
    if let Some(error) = response.error.as_deref() {
        fail(&format!("lokii: {error}"), 1);
    }

    if parsed.count_only {
        let count = response.total_count.unwrap_or(0);
        if count == 0 {
            if let Some(hint) = response.hint.as_deref() {
                eprintln!("lokii: no results; the path is excluded by index rule '{hint}'");
            }
        }
        if response.truncated == Some(true) {
            eprintln!("lokii: count reached internal scan cap ({count}); narrow query with --in or filters");
        }
        let mut out = BufWriter::new(io::stdout().lock());
        if let Err(e) = writeln!(out, "{count}").and_then(|_| out.flush()) {
            if e.kind() != ErrorKind::BrokenPipe {
                fail(&format!("lokii: write failed: {e}"), 1);
            }
        }
        return;
    }

    // 零命中时说明命中的排除规则；写到标准错误，不污染管道与 JSON 输出
    if let Some(hint) = response
        .hint
        .as_deref()
        .filter(|_| response.results.is_empty())
    {
        eprintln!("lokii: no results; the path is excluded by index rule '{hint}'");
    }

    let stdout = io::stdout();
    let mut sink = OutputSink::open(parsed.output.as_deref(), &stdout)
        .unwrap_or_else(|e| fail(&format!("lokii: failed to open output: {e}"), 1));

    let write_res = match parsed.format {
        Format::Lines => write_lines_batch(sink.as_write(), &response.results, parsed.print0),
        Format::Json => {
            writeln!(
                sink.as_write(),
                "{}",
                serde_json::to_string(&response.results).unwrap()
            )
        }
        Format::Jsonl => write_jsonl_batch(
            sink.as_write(),
            &response.results,
            &response.offline_indices,
            &response.display_names,
        ),
        Format::Envelope => {
            let mut env = serde_json::json!({
                "results": response.results,
                "count": response.results.len(),
                "hasMore": response.has_more.unwrap_or(false),
                "truncated": response.truncated.unwrap_or(false),
                "nextCursor": response.next_cursor,
                "isCaseSensitive": response.is_case_sensitive,
                "effectiveMode": response.effective_mode,
                "effectiveSort": response.effective_sort,
                "offlineIndices": response.offline_indices,
                "displayNames": response.display_names,
            });
            if let Some(hint) = response
                .hint
                .as_deref()
                .filter(|_| response.results.is_empty())
            {
                env["hint"] = serde_json::Value::String(hint.to_string());
            }
            writeln!(sink.as_write(), "{env}")
        }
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
            writeln!(
                sink.as_write(),
                "{}",
                serde_json::json!({ "items": items })
            )
        }
    };

    if let Err(e) = write_res.and_then(|_| sink.flush()) {
        if sink.is_stdout() && e.kind() == ErrorKind::BrokenPipe {
            return;
        }
        fail(&format!("lokii: write failed: {e}"), 1);
    }

    let item_count = response.results.len();
    let has_more = response.has_more == Some(true);
    let truncated = response.truncated == Some(true);
    if matches!(parsed.format, Format::Lines | Format::Json | Format::Jsonl) {
        if has_more {
            eprintln!(
                "lokii: output truncated at {item_count} items (more results available; use --all, --limit, --cursor, or --format envelope)"
            );
        } else if truncated {
            eprintln!(
                "lokii: output truncated at {item_count} items (reached internal scan cap; narrow query with --in or filters)"
            );
        }
    }
    if let Some(path) = sink.file_path() {
        eprintln!("lokii: wrote {item_count} items to {}", path.display());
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
        sort: request
            .sort
            .and_then(QuerySort::to_search_sort)
            .filter(|&s| s != SearchSort::Relevance),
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

fn run_stream_search(parsed: &ParsedSearchArgs, request: &Request) {
    let mut stream = UnixStream::connect(socket_path()).unwrap_or_else(|e| {
        fail(
            &format!("lokii: cannot reach Lokii ({e}); make sure the Lokii app is running"),
            2,
        )
    });
    stream.set_write_timeout(Some(IO_TIMEOUT)).unwrap_or_else(|e| {
        fail(&format!("lokii: socket setup failed: {e}"), 2)
    });
    stream
        .set_read_timeout(Some(STREAM_READ_TIMEOUT))
        .unwrap_or_else(|e| fail(&format!("lokii: socket setup failed: {e}"), 2));

    let mut req_line = serde_json::to_vec(request).unwrap();
    req_line.push(b'\n');
    stream.write_all(&req_line).unwrap_or_else(|e| {
        fail(&format!("lokii: failed to send request ({e})"), 2)
    });

    let stdout = io::stdout();
    let mut sink = OutputSink::open(parsed.output.as_deref(), &stdout)
        .unwrap_or_else(|e| fail(&format!("lokii: failed to open output: {e}"), 1));

    let mut json_started = false;
    let mut json_first = true;
    if parsed.format == Format::Json {
        if let Err(e) = sink.as_write().write_all(b"[") {
            if sink.is_stdout() && e.kind() == ErrorKind::BrokenPipe {
                return;
            }
            fail(&format!("lokii: write failed: {e}"), 1);
        }
        json_started = true;
    }

    let reader = BufReader::new(&stream);
    let mut done_summary = None;

    for line_res in reader.lines() {
        let line = match line_res {
            Ok(l) => l,
            Err(e) => {
                fail(&format!("lokii: stream read failed: {e}"), 1);
            }
        };
        if line.trim().is_empty() {
            continue;
        }
        let frame: StreamFrame = serde_json::from_str(&line).unwrap_or_else(|e| {
            fail(&format!("lokii: malformed stream frame: {e}"), 1)
        });
        match frame {
            StreamFrame::Batch {
                results,
                offline_indices,
                display_names,
            } => {
                let write_res = match parsed.format {
                    Format::Lines => write_lines_batch(sink.as_write(), &results, parsed.print0),
                    Format::Jsonl => write_jsonl_batch(
                        sink.as_write(),
                        &results,
                        &offline_indices,
                        &display_names,
                    ),
                    Format::Json => {
                        write_json_array_batch(sink.as_write(), &results, &mut json_first)
                    }
                    Format::Envelope | Format::Alfred => unreachable!("validated upfront"),
                };
                if let Err(e) = write_res {
                    if sink.is_stdout() && e.kind() == ErrorKind::BrokenPipe {
                        return;
                    }
                    fail(&format!("lokii: write failed: {e}"), 1);
                }
            }
            StreamFrame::Done {
                emitted,
                truncated,
                hint,
                error,
                ..
            } => {
                done_summary = Some((emitted, truncated, hint, error));
                break;
            }
        }
    }

    let Some((emitted, truncated, hint, error)) = done_summary else {
        fail("lokii: stream terminated unexpectedly before completion", 1);
    };
    if let Some(err) = error {
        fail(&format!("lokii: {err}"), 1);
    }

    if json_started {
        if let Err(e) = sink.as_write().write_all(b"]\n") {
            if sink.is_stdout() && e.kind() == ErrorKind::BrokenPipe {
                return;
            }
            fail(&format!("lokii: write failed: {e}"), 1);
        }
    }
    if let Err(e) = sink.flush() {
        if sink.is_stdout() && e.kind() == ErrorKind::BrokenPipe {
            return;
        }
        fail(&format!("lokii: write failed: {e}"), 1);
    }

    if emitted == 0 {
        if let Some(hint) = hint.as_deref() {
            eprintln!("lokii: no results; the path is excluded by index rule '{hint}'");
        }
    }

    if let Some(path) = sink.file_path() {
        if truncated {
            let cap = parsed.max_results.unwrap_or(lokii_core::search::DEFAULT_STREAM_MAX_RESULTS);
            eprintln!(
                "lokii: wrote {emitted} items to {} (truncated at --max-results {cap}; pass --max-results 0 for unlimited)",
                path.display()
            );
        } else {
            eprintln!("lokii: wrote {emitted} items to {}", path.display());
        }
    } else if truncated {
        let cap = parsed.max_results.unwrap_or(lokii_core::search::DEFAULT_STREAM_MAX_RESULTS);
        eprintln!(
            "lokii: output truncated at {emitted} items (--max-results {cap}; pass --max-results 0 for unlimited)"
        );
    }
}

fn write_lines_batch(out: &mut dyn Write, results: &[FileEntry], print0: bool) -> io::Result<()> {
    let delim = if print0 { b"\0" } else { b"\n" };
    for entry in results {
        out.write_all(entry.path.as_bytes())?;
        out.write_all(delim)?;
    }
    Ok(())
}

fn write_jsonl_batch(
    out: &mut dyn Write,
    results: &[FileEntry],
    offline_indices: &[usize],
    display_names: &std::collections::HashMap<usize, String>,
) -> io::Result<()> {
    let offline_set: HashSet<usize> = offline_indices.iter().copied().collect();
    for (idx, entry) in results.iter().enumerate() {
        let is_offline = offline_set.contains(&idx);
        let display_name = display_names.get(&idx).map(String::as_str);
        if !is_offline && display_name.is_none() {
            serde_json::to_writer(&mut *out, entry).map_err(io::Error::other)?;
        } else {
            let mut value = serde_json::to_value(entry).map_err(io::Error::other)?;
            if let Some(map) = value.as_object_mut() {
                if is_offline {
                    map.insert("isOffline".to_string(), serde_json::Value::Bool(true));
                }
                if let Some(dn) = display_name {
                    map.insert(
                        "displayName".to_string(),
                        serde_json::Value::String(dn.to_string()),
                    );
                }
            }
            serde_json::to_writer(&mut *out, &value).map_err(io::Error::other)?;
        }
        out.write_all(b"\n")?;
    }
    Ok(())
}

fn write_json_array_batch(
    out: &mut dyn Write,
    results: &[FileEntry],
    first: &mut bool,
) -> io::Result<()> {
    for entry in results {
        if !*first {
            out.write_all(b",")?;
        }
        *first = false;
        serde_json::to_writer(&mut *out, entry).map_err(io::Error::other)?;
    }
    Ok(())
}

fn parse_search_args(mut args: impl Iterator<Item = String>) -> Result<SearchCliAction, String> {
    let mut explicit_format: Option<Format> = None;
    let mut online_only = false;
    let mut match_path = false;
    let mut mode: Option<SearchMode> = None;
    let mut limit: Option<usize> = None;
    let mut case_sensitivity: Option<CaseSensitivity> = None;
    let mut sort: Option<QuerySort> = None;
    let mut scope_raw: Option<String> = None;
    let mut cursor: Option<String> = None;
    let mut all = false;
    let mut max_results: Option<usize> = None;
    let mut count_only = false;
    let mut output: Option<PathBuf> = None;
    let mut print0 = false;
    let mut words = Vec::new();

    let set_format = |explicit_format: &mut Option<Format>, next: Format| -> Result<(), String> {
        if let Some(prev) = *explicit_format {
            if prev != next {
                return Err(SEARCH_USAGE.to_string());
            }
        }
        *explicit_format = Some(next);
        Ok(())
    };

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => return Ok(SearchCliAction::Help),
            "--json" => set_format(&mut explicit_format, Format::Json)?,
            "--jsonl" => set_format(&mut explicit_format, Format::Jsonl)?,
            "--alfred" => set_format(&mut explicit_format, Format::Alfred)?,
            "--format" => {
                let val = args.next().ok_or_else(|| SEARCH_USAGE.to_string())?;
                let next = match val.as_str() {
                    "lines" => Format::Lines,
                    "json" => Format::Json,
                    "jsonl" => Format::Jsonl,
                    "envelope" => Format::Envelope,
                    "alfred" => Format::Alfred,
                    _ => return Err(SEARCH_USAGE.to_string()),
                };
                set_format(&mut explicit_format, next)?;
            }
            "--online-only" => online_only = true,
            "--match-path" | "-p" => match_path = true,
            "--mode" => {
                let value = args.next().ok_or_else(|| SEARCH_USAGE.to_string())?;
                let parsed_mode = serde_json::from_value::<SearchMode>(value.into())
                    .map_err(|_| SEARCH_USAGE.to_string())?;
                mode = Some(parsed_mode);
            }
            "--case" => {
                let value = args.next().ok_or_else(|| SEARCH_USAGE.to_string())?;
                let parsed_case = serde_json::from_value::<CaseSensitivity>(value.into())
                    .map_err(|_| SEARCH_USAGE.to_string())?;
                case_sensitivity = Some(parsed_case);
            }
            "--sort" => {
                let value = args.next().ok_or_else(|| SEARCH_USAGE.to_string())?;
                let parsed_sort = serde_json::from_value::<QuerySort>(value.into())
                    .map_err(|_| SEARCH_USAGE.to_string())?;
                sort = Some(parsed_sort);
            }
            "--limit" | "-n" => {
                let val = args.next().ok_or_else(|| SEARCH_USAGE.to_string())?;
                let parsed_limit: usize = val.parse().map_err(|_| SEARCH_USAGE.to_string())?;
                if parsed_limit == 0 {
                    return Err("lokii: --limit must be >= 1".to_string());
                }
                limit = Some(parsed_limit);
            }
            "--in" => {
                let val = args.next().ok_or_else(|| SEARCH_USAGE.to_string())?;
                if val.trim().is_empty() {
                    return Err("lokii: --in directory must not be empty".to_string());
                }
                scope_raw = Some(val);
            }
            "--cursor" => {
                let val = args.next().ok_or_else(|| SEARCH_USAGE.to_string())?;
                if val.trim().is_empty() {
                    return Err("lokii: --cursor must not be empty".to_string());
                }
                cursor = Some(val);
            }
            "--all" => all = true,
            "--max-results" => {
                let val = args.next().ok_or_else(|| SEARCH_USAGE.to_string())?;
                let cap: usize = val.parse().map_err(|_| SEARCH_USAGE.to_string())?;
                max_results = Some(cap);
            }
            "--count" => count_only = true,
            "--output" | "-o" => {
                let val = args.next().ok_or_else(|| SEARCH_USAGE.to_string())?;
                if val.trim().is_empty() {
                    return Err("lokii: --output file path must not be empty".to_string());
                }
                output = Some(PathBuf::from(val));
            }
            "--print0" | "-0" => print0 = true,
            "--" => {
                words.extend(args);
                break;
            }
            // 拼错的选项不能静默当查询词；要搜以 - 开头的词用 `--` 分隔
            _ if arg.starts_with('-') => return Err(SEARCH_USAGE.to_string()),
            _ => words.push(arg),
        }
    }

    if words.is_empty() && scope_raw.is_none() {
        return Err(SEARCH_USAGE.to_string());
    }

    let format = explicit_format.unwrap_or(Format::Lines);

    // 参数互斥校验
    if max_results.is_some() && !all {
        return Err("lokii: --max-results requires --all".to_string());
    }
    if print0 && format != Format::Lines {
        return Err("lokii: --print0 / -0 only supports lines output".to_string());
    }
    if count_only
        && (all
            || output.is_some()
            || cursor.is_some()
            || max_results.is_some()
            || print0
            || limit.is_some()
            || explicit_format.is_some())
    {
        return Err(SEARCH_USAGE.to_string());
    }
    if all
        && (cursor.is_some()
            || limit.is_some()
            || matches!(format, Format::Envelope | Format::Alfred))
    {
        return Err(SEARCH_USAGE.to_string());
    }

    let query = if words.is_empty() {
        "*".to_string()
    } else {
        words.join(" ")
    };

    Ok(SearchCliAction::Run(ParsedSearchArgs {
        query,
        mode,
        limit,
        case_sensitivity,
        online_only,
        match_path,
        sort,
        scope_raw,
        cursor,
        all,
        max_results,
        count_only,
        output,
        print0,
        format,
    }))
}

/// 在 CLI 进程上下文解析 `--in <DIR>`：展开 `~`、基于 `cwd` 解析相对路径并优先规范化以对齐本地索引。
fn resolve_scope_dir(raw: &str, cwd: &Path, home: Option<&Path>) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty directory path".to_string());
    }
    let expanded = if trimmed == "~" {
        home.ok_or_else(|| "cannot resolve ~ without HOME".to_string())?
            .to_path_buf()
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        home.ok_or_else(|| "cannot resolve ~/ without HOME".to_string())?
            .join(rest)
    } else {
        PathBuf::from(trimmed)
    };

    let absolute = if expanded.is_relative() {
        cwd.join(expanded)
    } else {
        expanded
    };

    if let Ok(canon) = std::fs::canonicalize(&absolute) {
        return Ok(canon.to_string_lossy().into_owned());
    }

    Ok(lexical_normalize(&absolute).to_string_lossy().into_owned())
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut stack: Vec<Component<'_>> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => match stack.last() {
                Some(Component::Normal(_)) => {
                    stack.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) | None => {}
                _ => {}
            },
            other => stack.push(other),
        }
    }
    let mut out = PathBuf::new();
    for comp in stack {
        out.push(comp.as_os_str());
    }
    if out.as_os_str().is_empty() {
        PathBuf::from("/")
    } else {
        out
    }
}

fn query(request: &Request) -> io::Result<Response> {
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
            match_path: Some(true),
            ..Default::default()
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

    #[test]
    fn parses_new_pagination_export_and_scope_flags_and_rejects_conflicts() {
        let env = parse_search_args(vec_args(&[
            "--in",
            "./src",
            "-n",
            "250",
            "--sort",
            "path_asc",
            "--case",
            "sensitive",
            "--format",
            "envelope",
            "--cursor",
            "tok123",
            "*.rs",
        ]))
        .unwrap();
        assert_eq!(
            env,
            SearchCliAction::Run(ParsedSearchArgs {
                query: "*.rs".to_string(),
                mode: None,
                limit: Some(250),
                case_sensitivity: Some(CaseSensitivity::Sensitive),
                online_only: false,
                match_path: false,
                sort: Some(QuerySort::PathAsc),
                scope_raw: Some("./src".to_string()),
                cursor: Some("tok123".to_string()),
                all: false,
                max_results: None,
                count_only: false,
                output: None,
                print0: false,
                format: Format::Envelope,
            })
        );

        let scope_default_query = parse_search_args(vec_args(&["--in", ".", "--all", "-0"])).unwrap();
        match scope_default_query {
            SearchCliAction::Run(p) => {
                assert_eq!(p.query, "*");
                assert!(p.all);
                assert!(p.print0);
                assert_eq!(p.format, Format::Lines);
            }
            _ => panic!("expected Run action"),
        }

        assert_eq!(
            parse_search_args(vec_args(&["--help"])).unwrap(),
            SearchCliAction::Help
        );

        // 互斥与非法输入必须拒绝
        for bad in [
            &["--all", "--cursor", "abc", "foo"][..],
            &["--all", "--limit", "10", "foo"][..],
            &["--all", "--format", "envelope", "foo"][..],
            &["--all", "--alfred", "foo"][..],
            &["--count", "--all", "foo"][..],
            &["--count", "--output", "out.txt", "foo"][..],
            &["--count", "--json", "foo"][..],
            &["--print0", "--json", "foo"][..],
            &["--max-results", "100", "foo"][..],
            &["--json", "--jsonl", "foo"][..],
            &["--limit", "0", "foo"][..],
            &["--in", "", "foo"][..],
            &["--format", "xml", "foo"][..],
        ] {
            assert!(parse_search_args(vec_args(bad)).is_err(), "expected err for {bad:?}");
        }
    }

    #[test]
    fn resolves_scope_dir_relative_tilde_and_missing_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let canon_tmp = tmp.path().canonicalize().unwrap();
        let sub = canon_tmp.join("sub/nested");
        std::fs::create_dir_all(&sub).unwrap();

        assert_eq!(
            resolve_scope_dir(".", &canon_tmp, Some(&canon_tmp)).unwrap(),
            canon_tmp.to_string_lossy()
        );
        assert_eq!(
            resolve_scope_dir("./sub/nested", &canon_tmp, Some(&canon_tmp)).unwrap(),
            sub.to_string_lossy()
        );
        assert_eq!(
            resolve_scope_dir("..", &sub, Some(&canon_tmp)).unwrap(),
            canon_tmp.join("sub").to_string_lossy()
        );
        assert_eq!(
            resolve_scope_dir("~/sub/nested", Path::new("/"), Some(&canon_tmp)).unwrap(),
            sub.to_string_lossy()
        );
        // 未挂载或不存在目录仍按词法绝对化返回
        assert_eq!(
            resolve_scope_dir("/Volumes/OfflineShare/Projects/../Docs/", &canon_tmp, Some(&canon_tmp)).unwrap(),
            "/Volumes/OfflineShare/Docs"
        );
    }
}
