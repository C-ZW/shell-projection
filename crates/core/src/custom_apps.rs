//! Declarative, single-user apps. Commands are trusted user-authored code;
//! read/write classification is a routing contract, not a shell sandbox.
use crate::{
    Result,
    target::quote,
    transport::{ExecOptions, Transport},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

fn remember_default() -> bool {
    true
}
fn timeout() -> u64 {
    20
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppDefinition {
    pub version: u32,
    pub name: String,
    pub icon: String,
    #[serde(default)]
    pub description: String,
    pub targets: BTreeMap<String, String>,
    #[serde(default)]
    pub inputs: Vec<Input>,
    pub implementation: Implementation,
    pub views: Vec<View>,
    #[serde(default)]
    pub actions: Vec<Action>,
    #[serde(default)]
    pub refresh_seconds: u64,
    #[serde(default)]
    pub read_on_open: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    pub id: String,
    pub label: String,
    pub kind: InputKind,
    #[serde(default)]
    pub sensitive: bool,
    #[serde(default = "remember_default")]
    pub remember: bool,
    #[serde(default)]
    pub default: String,
    #[serde(default)]
    pub required: bool,
    pub min: Option<i64>,
    pub max: Option<i64>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InputKind {
    Text,
    Number,
    Textarea,
    Password,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Implementation {
    #[serde(default)]
    pub read: BTreeMap<String, Binding>,
    #[serde(default)]
    pub write: BTreeMap<String, Binding>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    pub target: String,
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    pub parser: Parser,
    #[serde(default = "timeout")]
    pub timeout_seconds: u64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Parser {
    Text,
    Lines,
    Json,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct View {
    pub label: String,
    pub kind: ViewKind,
    pub source: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ViewKind {
    Text,
    Output,
    List,
    Table,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Action {
    pub id: String,
    pub label: String,
    pub operation: String,
    #[serde(default)]
    pub refresh: Vec<String>,
    #[serde(default)]
    pub confirmation: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavedApp {
    pub id: String,
    pub revision: u64,
    pub definition: AppDefinition,
}
#[derive(Serialize)]
pub struct Execution {
    pub stdout: String,
    pub stderr: String,
    pub code: i32,
    pub data: Value,
    pub parse_error: Option<String>,
    pub finished_at: u64,
}
impl Input {
    pub fn persistable(&self) -> bool {
        let id = self.id.to_ascii_lowercase();
        self.remember
            && !self.sensitive
            && self.kind != InputKind::Password
            && ![
                "password",
                "passphrase",
                "token",
                "secret",
                "api_key",
                "apikey",
                "credential",
            ]
            .iter()
            .any(|word| id.contains(word))
    }
}
fn check_text(text: &str, max: usize, empty: bool) -> Result<()> {
    if (!empty && text.trim().is_empty()) || text.len() > max || text.contains('\0') {
        return Err("文字為空、過長或包含 NUL".into());
    }
    Ok(())
}
fn identifier(id: &str) -> Result<()> {
    if id.is_empty()
        || id.len() > 48
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(format!("識別名稱無效：{id}"));
    }
    Ok(())
}
fn interpolate(text: &str, values: &BTreeMap<String, String>) -> Result<String> {
    let mut rest = text;
    let mut output = String::new();
    while let Some((head, tail)) = rest.split_once("{{") {
        output.push_str(head);
        let (key, next) = tail.split_once("}}").ok_or("參數缺少 }}")?;
        output.push_str(
            values
                .get(key)
                .ok_or_else(|| format!("找不到參數：{key}"))?,
        );
        rest = next;
    }
    output.push_str(rest);
    Ok(output)
}
impl AppDefinition {
    pub fn validate(&self) -> Result<()> {
        if self.version != 1 {
            return Err("不支援的 App 定義版本".into());
        }
        check_text(&self.name, 240, false)?;
        check_text(&self.description, 2000, true)?;
        if ![
            "file",
            "folder",
            "terminal",
            "processes",
            "editor",
            "settings",
            "launcher",
            "computer",
        ]
        .contains(&self.icon.as_str())
        {
            return Err("圖示無效".into());
        }
        if self.targets.is_empty()
            || self.targets.len() > 8
            || self.inputs.len() > 24
            || self.views.is_empty()
            || self.views.len() > 16
            || self.actions.len() > 16
            || self.implementation.read.len() > 16
            || self.implementation.write.len() > 16
        {
            return Err("App 元件數量超出限制".into());
        }
        if self.refresh_seconds != 0 && !(5..=3600).contains(&self.refresh_seconds) {
            return Err("更新間隔需為 0 或 5–3600 秒".into());
        }
        for (id, label) in &self.targets {
            identifier(id)?;
            check_text(label, 240, false)?;
        }
        let mut defaults = BTreeMap::new();
        for input in &self.inputs {
            identifier(&input.id)?;
            if (input.sensitive || input.kind == InputKind::Password) && !input.default.is_empty() {
                return Err("敏感欄位不可設定明文預設值".into());
            }
            check_text(&input.label, 240, false)?;
            check_text(&input.default, 8192, true)?;
            if defaults
                .insert(input.id.clone(), input.default.clone())
                .is_some()
            {
                return Err("表單參數重複".into());
            }
            if input.min.zip(input.max).is_some_and(|(a, b)| a > b) {
                return Err("參數最小值大於最大值".into());
            }
            if input.kind == InputKind::Number && !input.default.is_empty() {
                validate_number(input, &input.default)?;
            }
        }
        for (id, binding) in self
            .implementation
            .read
            .iter()
            .chain(self.implementation.write.iter())
        {
            identifier(id)?;
            if !self.targets.contains_key(&binding.target) {
                return Err(format!("找不到 target：{}", binding.target));
            }
            if binding.program.is_empty()
                || binding.program.starts_with('-')
                || !binding
                    .program
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"/._+-".contains(&b))
            {
                return Err("program 需為命令名稱或路徑；Shell 腳本請使用 sh 與 -c 參數".into());
            }
            if shell_script_embeds_placeholder(&binding.program, &binding.args) {
                return Err("Shell 程式碼不可插入表單值；請透過位置參數 $1、$2 傳入".into());
            }
            if binding.args.len() > 64 || !(1..=60).contains(&binding.timeout_seconds) {
                return Err("命令參數或逾時設定無效".into());
            }
            let mut length = binding.program.len();
            for arg in &binding.args {
                check_text(arg, 16000, true)?;
                interpolate(arg, &defaults)?;
                length += arg.len();
            }
            if length > 24000 {
                return Err("命令定義過長".into());
            }
        }
        for view in &self.views {
            check_text(&view.label, 240, false)?;
            if !self.implementation.read.contains_key(&view.source) {
                return Err(format!("畫面只能綁定 read source：{}", view.source));
            }
        }
        let mut actions = BTreeSet::new();
        for action in &self.actions {
            identifier(&action.id)?;
            check_text(&action.label, 240, false)?;
            if !actions.insert(&action.id) {
                return Err("按鈕識別名稱重複".into());
            }
            if !self.implementation.write.contains_key(&action.operation) {
                return Err("按鈕需綁定 write operation".into());
            }
            for source in &action.refresh {
                if !self.implementation.read.contains_key(source) {
                    return Err("更新來源不存在".into());
                }
            }
            if let Some(message) = &action.confirmation {
                check_text(message, 2000, false)?;
            }
        }
        Ok(())
    }
    pub fn parameters(&self, input: &BTreeMap<String, String>) -> Result<BTreeMap<String, String>> {
        if input
            .keys()
            .any(|key| !self.inputs.iter().any(|field| &field.id == key))
        {
            return Err("未知的表單參數".into());
        }
        let mut output = BTreeMap::new();
        for field in &self.inputs {
            let value = input.get(&field.id).unwrap_or(&field.default);
            check_text(value, 8192, !field.required)
                .map_err(|_| format!("{}：請填寫有效的值", field.label))?;
            if field.kind == InputKind::Number && !value.is_empty() {
                validate_number(field, value)?;
            }
            output.insert(field.id.clone(), value.clone());
        }
        Ok(output)
    }
}
const SHELLS: [&str; 10] = [
    "sh", "bash", "dash", "zsh", "ksh", "ash", "mksh", "fish", "csh", "tcsh",
];
fn basename(text: &str) -> &str {
    text.rsplit('/').next().unwrap_or("")
}
/// Index of the command word after a wrapper's own options and operands, or
/// None when `name` is not a wrapper this guard knows (`env`, `busybox`,
/// `nice`, `nohup`, `timeout`, `sudo`, `doas`, `setsid`, `exec`, `command`).
fn wrapped_command(name: &str, words: &[&str], at: usize) -> Option<usize> {
    // Options that take a separate value, per wrapper.
    let valued: &[&str] = match name {
        "env" => &["-u", "-C", "-S"],
        "nice" => &["-n"],
        "timeout" => &["-s", "-k"],
        "sudo" | "doas" => &["-u", "-g", "-C", "-h", "-p", "-U", "-D", "-R"],
        "busybox" | "nohup" | "setsid" | "exec" | "command" => &[],
        _ => return None,
    };
    let mut i = at + 1;
    while let Some(word) = words.get(i) {
        if *word == "--" {
            i += 1;
            break;
        }
        if name == "busybox" {
            break;
        }
        if valued.contains(word) {
            i += 2;
        } else if (word.starts_with('-') && word.len() > 1) || (name == "env" && word.contains('='))
        {
            i += 1;
        } else {
            break;
        }
    }
    if name == "timeout" {
        i += 1; // the duration
    }
    (i < words.len()).then_some(i)
}
/// A guard for a trusted author, not a sandbox. A shell is recognised only in
/// command position: the program itself, or the command word after the
/// wrappers `wrapped_command` knows (`busybox sh`, `env -i A=1 bash`,
/// `nice -n 5 env sh`). Operands of any other program are data, even when one
/// is named `sh`. After the shell, a `-c`-style flag (`-c`, `-ec`, `-lc`;
/// option words and `--` may sit before it) is followed by the script (the
/// first word after it that is not an option, `-o NAME` included); the guard
/// is true when that script contains a `{{placeholder}}`. Words after the
/// script are positional parameters and may use placeholders.
fn shell_script_embeds_placeholder(program: &str, args: &[String]) -> bool {
    let words: Vec<&str> = std::iter::once(program)
        .chain(args.iter().map(String::as_str))
        .collect();
    let mut at = 0;
    while let Some(word) = words.get(at) {
        let name = basename(word);
        if SHELLS.contains(&name) {
            return script_embeds_placeholder(&words[at + 1..]);
        }
        match wrapped_command(name, &words, at) {
            Some(next) => at = next,
            None => return false,
        }
    }
    false
}
fn script_embeds_placeholder(words: &[&str]) -> bool {
    let mut rest = words.iter();
    let mut flagged = false;
    while let Some(word) = rest.next() {
        let option = word.starts_with('-') || word.starts_with('+');
        if !flagged {
            if word.starts_with('-') && !word.starts_with("--") && word.contains('c') {
                flagged = true;
            } else if !option {
                break; // a script file: the later words are its arguments
            } else if matches!(*word, "-o" | "+o") {
                rest.next();
            }
        } else if matches!(*word, "-o" | "+o") {
            rest.next();
        } else if !option {
            return word.contains("{{");
        }
    }
    false
}
fn validate_number(input: &Input, text: &str) -> Result<()> {
    let value: i64 = text
        .parse()
        .map_err(|_| format!("{} 必須是整數", input.label))?;
    if input.min.is_some_and(|min| value < min) || input.max.is_some_and(|max| value > max) {
        return Err(format!("{} 超出允許範圍", input.label));
    }
    Ok(())
}
pub trait CommandTarget: Send + Sync {
    fn execute(
        &self,
        binding: &Binding,
        parameters: &BTreeMap<String, String>,
    ) -> Result<Execution>;
}
pub struct ShellCommandTarget(pub Arc<dyn Transport>);
impl CommandTarget for ShellCommandTarget {
    fn execute(
        &self,
        binding: &Binding,
        parameters: &BTreeMap<String, String>,
    ) -> Result<Execution> {
        let mut command = quote(&binding.program);
        for arg in &binding.args {
            command.push(' ');
            command.push_str(&quote(&interpolate(arg, parameters)?));
        }
        if command.len() > 32768 {
            return Err("展開後的命令過長".into());
        }
        let result = self.0.exec(
            &command,
            ExecOptions {
                timeout: Duration::from_secs(binding.timeout_seconds),
                max_bytes: 1024 * 1024,
                ..Default::default()
            },
        )?;
        let stdout = String::from_utf8(result.stdout)
            .map_err(|_| "輸出不是 UTF-8；操作可能已完成，請查證裝置狀態")?;
        let stderr = String::from_utf8_lossy(&result.stderr).into_owned();
        let parsed = match binding.parser {
            Parser::Text => Ok(Value::String(stdout.clone())),
            Parser::Lines => Ok(serde_json::json!(stdout.lines().collect::<Vec<_>>())),
            Parser::Json => {
                serde_json::from_str(&stdout).map_err(|e| format!("JSON 解析失敗：{e}"))
            }
        };
        let (data, parse_error) = match parsed {
            Ok(data) => (data, None),
            Err(error) => (Value::Null, Some(error)),
        };
        Ok(Execution {
            stdout,
            stderr,
            code: result.code,
            data,
            parse_error,
            finished_at: crate::now(),
        })
    }
}
pub type Targets = BTreeMap<String, Arc<dyn CommandTarget>>;
pub struct AppReadSource<'a> {
    pub bindings: &'a BTreeMap<String, Binding>,
    pub targets: &'a Targets,
}
pub struct AppWriteSource<'a> {
    pub bindings: &'a BTreeMap<String, Binding>,
    pub targets: &'a Targets,
}
fn invoke(
    bindings: &BTreeMap<String, Binding>,
    targets: &Targets,
    operation: &str,
    parameters: &BTreeMap<String, String>,
) -> Result<Execution> {
    let binding = bindings.get(operation).ok_or("此 source 不支援該操作")?;
    targets
        .get(&binding.target)
        .ok_or("尚未綁定操作的 target")?
        .execute(binding, parameters)
}
impl AppReadSource<'_> {
    pub fn invoke(&self, op: &str, parameters: &BTreeMap<String, String>) -> Result<Execution> {
        invoke(self.bindings, self.targets, op, parameters)
    }
}
impl AppWriteSource<'_> {
    pub fn invoke(&self, op: &str, parameters: &BTreeMap<String, String>) -> Result<Execution> {
        invoke(self.bindings, self.targets, op, parameters)
    }
}

pub struct CustomAppStore {
    path: PathBuf,
}
pub fn parse_definition(bytes: &[u8]) -> Result<AppDefinition> {
    if bytes.len() > 256 * 1024 {
        return Err("App 定義上限為 256 KiB".into());
    }
    let definition: AppDefinition =
        serde_json::from_slice(bytes).map_err(|e| format!("App 定義格式錯誤：{e}"))?;
    definition.validate()?;
    Ok(definition)
}
impl CustomAppStore {
    pub fn new(directory: &Path) -> Self {
        Self {
            path: directory.join("custom-apps.json"),
        }
    }
    pub fn read(&self) -> Result<Vec<SavedApp>> {
        let bytes = match fs::File::open(&self.path) {
            Ok(file) => {
                let mut bytes = Vec::new();
                file.take(16 * 1024 * 1024 + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|e| e.to_string())?;
                bytes
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.to_string()),
        };
        if bytes.len() > 16 * 1024 * 1024 {
            return Err("App 設定檔過大".into());
        }
        let apps: Vec<SavedApp> =
            serde_json::from_slice(&bytes).map_err(|e| format!("App 設定檔損壞：{e}"))?;
        let mut ids = BTreeSet::new();
        if apps.len() > 64 {
            return Err("最多 64 個自訂 App".into());
        }
        for app in &apps {
            if uuid::Uuid::parse_str(&app.id).is_err() || app.revision == 0 || !ids.insert(&app.id)
            {
                return Err("App 識別資訊無效".into());
            }
            app.definition.validate()?;
        }
        Ok(apps)
    }
    pub fn save(
        &self,
        id: Option<&str>,
        revision: Option<u64>,
        definition: AppDefinition,
    ) -> Result<SavedApp> {
        definition.validate()?;
        if serde_json::to_vec(&definition)
            .map_err(|e| e.to_string())?
            .len()
            > 256 * 1024
        {
            return Err("App 定義過大".into());
        }
        let mut apps = self.read()?;
        let saved = if let Some(id) = id {
            let entry = apps.iter_mut().find(|a| a.id == id).ok_or("找不到 App")?;
            if Some(entry.revision) != revision {
                return Err("App 定義已變更，請重新開啟編輯器".into());
            }
            entry.revision = entry.revision.checked_add(1).ok_or("版本超出限制")?;
            entry.definition = definition;
            entry.clone()
        } else {
            if apps.len() >= 64 {
                return Err("最多 64 個自訂 App".into());
            }
            let saved = SavedApp {
                id: uuid::Uuid::new_v4().to_string(),
                revision: 1,
                definition,
            };
            apps.push(saved.clone());
            saved
        };
        self.write(&apps)?;
        Ok(saved)
    }
    pub fn remove(&self, id: &str, revision: u64) -> Result<()> {
        let mut apps = self.read()?;
        let index = apps
            .iter()
            .position(|a| a.id == id && a.revision == revision)
            .ok_or("App 已變更或不存在")?;
        apps.remove(index);
        self.write(&apps)
    }
    fn write(&self, apps: &[SavedApp]) -> Result<()> {
        let parent = self.path.parent().ok_or("設定目錄無效")?;
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        let temp = parent.join(format!(".custom-apps-{}.tmp", uuid::Uuid::new_v4()));
        let result = (|| {
            let mut options = fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(&temp).map_err(|e| e.to_string())?;
            file.write_all(&serde_json::to_vec_pretty(apps).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
            file.sync_all().map_err(|e| e.to_string())?;
            fs::rename(&temp, &self.path).map_err(|e| e.to_string())
        })();
        if result.is_err() {
            let _ = fs::remove_file(temp);
        }
        result
    }
}

impl AppDefinition {
    /// Describes the current declarative command bindings without executing them.
    pub fn describe_operations(&self) -> Value {
        use crate::operation_catalog::{OperationDescriptor, ResultKind, SourceKind, object};
        let properties: serde_json::Map<String, Value> = self
            .inputs
            .iter()
            .map(|input| {
                let mut schema =
                    serde_json::json!({"type":"string","description":input.label,"maxLength":8192});
                if input.required {
                    schema["minLength"] = serde_json::json!(1);
                }
                if input.kind == InputKind::Number {
                    schema["description"] = serde_json::json!(format!(
                        "{}; integer encoded as a string; min={:?}, max={:?}",
                        input.label, input.min, input.max
                    ));
                }
                if !input.persistable() {
                    schema["writeOnly"] = serde_json::json!(true);
                }
                (input.id.clone(), schema)
            })
            .collect();
        let required: Vec<_> = self
            .inputs
            .iter()
            .filter(|input| input.required && input.default.is_empty())
            .map(|input| input.id.as_str())
            .collect();
        let input_schema = object(Value::Object(properties), &required);
        let operations:Vec<_>=[(SourceKind::Read,&self.implementation.read),(SourceKind::Write,&self.implementation.write)].into_iter().flat_map(|(source,bindings)|bindings.iter().map({let input_schema=&input_schema;move |(name,binding)| {
            let data_schema=match binding.parser {Parser::Text=>serde_json::json!({"type":"string"}),Parser::Lines=>serde_json::json!({"type":"array","items":{"type":"string"}}),Parser::Json=>serde_json::json!({})};
            let descriptor=OperationDescriptor {
                operation:name.clone(),source,description:format!("{}: {} operation on target alias {}",self.name,name,binding.target),
                input_schema:input_schema.clone(),output_schema:object(serde_json::json!({"stdout":{"type":"string"},"stderr":{"type":"string"},"code":{"type":"integer"},"data":{"anyOf":[data_schema,{"type":"null"}]},"parse_error":{"type":["string","null"]},"finished_at":{"type":"integer"}}),&["stdout","stderr","code","data","parse_error","finished_at"]),
                result_kind:ResultKind::Json,examples:vec![],retry_guidance:"Read/write classification is author-declared. Inspect results before retrying; never automatically replay writes.".into()
            };
            serde_json::json!({"descriptor":descriptor,"targetAlias":binding.target,"timeoutSeconds":binding.timeout_seconds})
        }})).collect();
        serde_json::json!({"apiVersion":crate::api::VERSION,"appName":self.name,"operations":operations,"targets":self.targets,"execution":"Uses the existing custom App executor. Describing does not bind sessions, install or execute an App."})
    }
}
