# Rust Driver、Source 與 Target

核心 crate：`crates/core`（`shell-projection-core`）。核心不依賴 Tauri、Node.js 或桌面 UI；Tauri 只負責 IPC、視窗事件與原生對話框。

## 操作邊界

```text
桌面 UI
  → Tauri request（驗證來源、參數、連線世代）
    ├─ ReadSource.invoke(ReadOperation, input)
    │    → implementation.read[operation].{ target, execute }
    └─ WriteSource.invoke(WriteOperation, input)
         → implementation.write[operation].{ target, execute }
                → Rust target → Local / SSH / Serial transport → Shell
```

`ReadOperation` 與 `WriteOperation` 是不同的 enum；Rust 呼叫端不能將 `WriteOperation::Save` 傳入 `ReadSource::invoke`。`ReadTarget` 和 `WriteTarget` 是獨立 trait，實作可以只提供其中一種。

Implementation 是受信任的程式碼。型別分離限制 API 使用方式，不是隔離任意第三方程式碼的沙箱；read handler 仍應遵守只讀契約。

## 每個操作獨立選擇 Target

`Implementation::posix(read_target, write_target)` 建立預設 bindings；每個 binding 有 `target` 名稱與 `execute` handler。兩個 source 各有自己的 target registry，不必共用執行物件。

```rust
use std::{collections::HashMap, sync::Arc};
use shell_projection_core::operations::*;

fn custom_sources(
    reader: Arc<dyn ReadTarget>,
    writer: Arc<dyn WriteTarget>,
    metrics: Arc<dyn ReadTarget>,
) -> shell_projection_core::Result<(ReadSource, WriteSource)> {
    let mut implementation = Implementation::posix("snapshot", "device");

    // 單獨替換程序查詢的 target。也能提供自訂 execute handler。
    implementation.read.insert(
        ReadOperation::Processes,
        ReadBinding::new("metrics", ReadOperation::Processes),
    );

    let read = ReadSource::new(
        implementation.read,
        HashMap::from([("snapshot".into(), reader), ("metrics".into(), metrics)]),
    )?;
    let write = WriteSource::new(
        implementation.write,
        HashMap::from([("device".into(), writer)]),
    )?;
    Ok((read, write))
}
```

自訂 `execute` handler 是 `Arc<dyn Fn(&dyn ReadTarget, Value) -> Result<ReadOutput> + Send + Sync>`；write handler 使用 `WriteTarget` 並回傳 JSON `Value`。例如同一 operation 可先轉換 input，再呼叫不同 target 方法。

讀快取、寫實際裝置時，版本檢查必須在 write target 對實際內容進行。路徑、內容版本與回傳格式的一致性由 implementation 負責。

## 本機 Mac

```rust
use shell_projection_core::{operations::{ReadOperation, WriteOperation}, target::Driver};
use serde_json::{json, Value};

fn example() -> shell_projection_core::Result<()> {
    let driver = Driver::macos()?;
    let info = driver.read.invoke(ReadOperation::Info, Value::Null)?.json()?;
    let listing = driver.read.invoke(ReadOperation::List, info["home"].clone())?.json()?;
    println!("{listing}");

    // 儲存使用獨立 source；version 來自先前 ReadOperation::Read 的結果。
    // driver.write.invoke(WriteOperation::Save, json!({ path, content, version }))?;
    driver.disconnect();
    Ok(())
}
```

`ShellTarget` 根據 `Platform::Mac`／`Platform::Linux` 選擇平台實作。檔案操作共用 POSIX 命令；macOS 程序使用 `ps` 的 RSS 與啟動資訊，Linux 使用 `/proc`。

新增 HTTP、資料庫或其他 target 只需實作 trait，不需要繼承 Shell adapter。

## 操作契約

| Source / enum | IPC operation | Input | Result |
| --- | --- | --- | --- |
| read `Info` | `system.info` | 無 | HOME、OS、driver、能力等資訊 |
| read `List` | `files.list` | 絕對路徑字串 | `{ path, entries, fetchedAt }` |
| read `Read` | `files.read` | 絕對路徑字串 | `{ path, content, version, bytes }` |
| read `Download` | `files.download` | 絕對路徑字串 | `ReadOutput::Bytes(Vec<u8>)` |
| read `Processes` | `processes.list` | 無 | `{ rows, fetchedAt, memory }` |
| write `Save` | `files.write` | `{ path, content, version }` | 寫入驗證後的檔案內容與版本 |
| write `Mkdir` | `files.mkdir` | 絕對路徑字串 | null；失敗回傳 Err |
| write `Rename` | `files.rename` | `{ from, to }` | null；失敗回傳 Err |
| write `Remove` | `files.remove` | `{ path, directory }` | null；失敗回傳 Err |
| write `Terminate` | `processes.terminate` | `{ pid, startTime }` | null；代表 SIGTERM 已送出 |
| write `Run` | `programs.run` | `{ command, cwd }` | `{ stdout, stderr, code, finishedAt }` |

`entries` 提供 `name`、`path`、`type`、`hidden`。程序 row 提供 `pid`、`ppid`、`name`、`state`、`startTime`，以及 `residentBytes`（macOS）或 `virtualBytes`（Linux）。`startTime` 是 driver 定義的不透明識別字串，UI 只原樣傳回。

檔案 `version` 是原始 bytes 的 SHA-256。文字讀取保留 UTF-8 BOM 與換行；不同的 reader 和 writer 不需要共用記憶體中的檔案版本表。

## Transport

- `LocalTransport`：Rust 啟動 `/bin/sh -c`；以非阻塞 pipe 收集輸出，限制大小與執行期限。逾時或中斷時停止自行建立的程序群組。
- `SshTransport`：Rust `ssh2`／libssh2。驗證主機 SHA-256 指紋後才做密碼、私鑰或 agent 驗證。CLI 和 PTY 使用不同 channel；保留 stdout、stderr 與退出狀態。
- `SerialTransport`：Rust `serialport`（pty 則以 raw fd 開啟），單一命令佇列。啟用 GUI 模式時同步 shell、實際試用（非僅檢查名稱）以協商編碼（上傳 `base64 -d` 或 `printf` 八進位跳脫；下載 `base64`、`od` 或 `hexdump`）與校驗工具（`cksum`、`sha256sum`、`md5sum`，皆無時改為讀回比對，並確認檔案在預期長度處結束，較長的檔案不算相符），並使用可寫入的暫存目錄。命令與 stdin 以每行不超過 300 字元、每次往返不超過約 900 bytes 的短框分段上傳、逐段確認，驗證後才執行；輸出寫入暫存檔後分段校驗取回。可寫入檔案，命令長度不受單行限制；逾時依鮑率與資料量計算。

### Serial 細節

- **獨占開啟**：開啟前先在使用者的 runtime／暫存目錄（`$XDG_RUNTIME_DIR` 或 `$TMPDIR` 下的 `shell-projection-<uid>/`，0700）取得以裝置正規路徑命名的鎖檔 `flock`（macOS 的 `/dev/cu.X` 與 `/dev/tty.X` 共用同一把），再對裝置描述元本身 `flock(LOCK_EX|LOCK_NB)`；實體埠另有 `serialport` 設定的 TIOCEXCL。macOS 上 TIOCEXCL 擋不住同一使用者再次開啟 pty，但 pty slave 的 `flock` 有效。第二個開啟者（同程序或其他程序，例如桌面與 MCP）立即失敗：「Serial 連接埠正由另一個 Shell Projection 程序使用（PID n）」。中斷連線時立即關閉描述元；drop 與程序結束（含 SIGKILL）也會由核心釋放鎖。不使用 `flock` 的其他程式（如 `screen`）不受此限制。
- **暫存目錄**：`<候選目錄>/.shell-projection-serial-<session>`，內含擁有者標記 `o`（shell PID 與 Linux boot id）。接管時只清除可證明已失效的其他 session 目錄：不同 boot、同一個 shell 的舊 session、或擁有者 PID 已不存在（Linux 用 `/proc/<pid>`，否則 `kill -0`）；沒有標記的目錄只在 `find -mmin +1440` 能判定已超過一天時才刪除；目前的目錄永不刪除。PID 重用只會讓失效目錄被保留（安全方向）。
- **執行**：腳本的 stdout 與 stderr 直接重導到兩個暫存檔（不經管線），shell 只等待腳本本身；背景子程序（如 `sleep 30 &`、daemon）繼承這些檔案也不會延遲結束狀態。腳本結束時各取最多 `max_bytes + 1` bytes 的快照；`max_bytes` 限制 stdout 與 stderr 的**合計**（與 Local／SSH 相同），超過時回報「Serial 命令輸出超過限制」。stderr 為空時不需額外往返（狀態回覆含兩個串流的長度；沒有 `wc` 時至少回報是否為空）。兩個串流各自完整，但彼此間的輸出先後順序不保留。逾時時送出 Ctrl-C，執行中的子 shell 一併結束，回報「Serial 命令逾時，已中斷命令」。
- **失敗分級**：(1) *軟性失敗*：重試用盡但 shell 仍回應重新同步時，只讓該操作失敗、維持連線與 GUI 模式，並說明命令是否執行過（「操作未完成也未執行命令」可直接重試；「命令結果未知」需先查證；「命令已執行，但輸出未能完整取回」）。損壞的回覆框（框界錯誤或無法解析）會立即重送，不必等逾時；損壞與逾時分開計算次數。每個 staged 命令仍以 high-water mark 保證最多執行一次：命令編號先寫入暫存檔、再改名覆蓋 `h` 並讀回確認，確認成功才執行；寫入失敗（例如空間不足）時舊的 `h` 不會被截斷，命令不執行，回報「無法寫入執行編號，命令未執行」或空間不足訊息。失敗後會把該命令編號封存，遲到的副本不會執行。(2) *回到主控台*：每次重新同步都核對 session 標記（`$_spd`；探測回覆中標記送兩次，兩份不同即視為雜訊損壞，且須連續兩次得到同一個不同標記才判定）；標記消失或改變表示 shell 已登出或被取代；若期間出現開機訊息或登入提示（`[    0.000000]`、`Linux version`、`Please press Enter to activate this console`、`login:`、`Password:` 等），則判定為重新開機。兩者都離開 GUI 模式、發出通知並恢復主控台串流，連線保持。一旦看到 bootloader 或 kernel 輸出（`U-Boot`、`Booting Linux`、`Linux version`、`[    0.000000]`、`reboot: Restarting system`），transport 不再送出任何輸入（同步探測、逾時中斷用的 Ctrl-C 都不送），直接回到主控台：開機期間的輸入可能中斷 autoboot，或落入早期開機提示（OpenWrt QEMU 實測：開機中送入的輸入會讓 console 停在「Please press Enter to activate this console」後再也沒有 shell）。接管（`gui_mode(true)`）前也會先觀察約 100 ms 的輸出，若仍是開機訊息則回報「Target 正在開機」，不送任何輸入；這只能攔住正在輸出的開機過程，開機中的長時間靜默期仍無法分辨。(3) *中斷連線*：連結本身失敗，或重新同步失敗且沒有開機／登入跡象。
- **暫存空間不足**：暫存檔寫入失敗（shell 回報寫入狀態，且兩次寫入 4 KiB 測試檔都失敗）時回報暫存目錄與 `df -k` 的可用空間，刪除本次暫存的檔案（保留 session 標記），連線保持。若連輸出擷取檔都無法建立，命令不會執行。
- **回到主控台**：`gui_mode(false)` 會等待執行中的操作，還原接管時修改的 tty 設定（`stty -g` 快照；沒有快照但有 `stty` 時用 `stty sane`），刪除暫存目錄，恢復主控台事件串流；之後可再次 `gui_mode(true)`。桌面裝置視窗以「回到主控台」提供；MCP 沒有主控台，若 session 已回到主控台（例如裝置重開機後自動登入），再次 `session_connect` 會重新接管。
- **限制**：線路雜訊仍可能在沒有 `stty` 的 target（例如 OpenWrt）上被 tty 解讀成 Ctrl-C／Ctrl-D／Ctrl-Z，中斷命令或登出 shell；本實作不防止，只在之後偵測（回到主控台）。執行中的命令遇到重新同步會被 Ctrl-C 中斷。

連線設定採欄位白名單寫入，排除密碼、密語與私鑰內容。修改操作在連線內排隊，執行前重新檢查 session generation；重連不會把舊操作送到新 Target。

## 測試

`npm test` 先產生前端資源，再以 `cargo test --workspace` 測試 typed source 路由、真實 macOS CLI 檔案／程序操作、讀寫衝突、憑證設定、Serial framing 與 Rust SSH client。SSH server 僅為測試 fixture，以 Node 啟動，綁定 loopback；不隨桌面 app 發行。

`npm run test:ui` 使用實際 Tauri／WKWebView 和 Rust IPC，在獨立暫存目錄驗證桌面操作。測試入口只編入 debug binary，且需明確設定測試環境；release binary 不包含這個命令。

真實 Embedded Linux、BusyBox 與 Serial 硬體相容性仍需逐台驗證。免 agent 的 Shell 操作不是檔案交易；版本檢查和替換之間，以及 PID 核對和 signal 之間，仍存在競態。
