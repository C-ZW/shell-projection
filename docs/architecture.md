# 架構

Shell Projection 讓只有命令列的嵌入式 Linux 裝置，由 PC 提供它自己做不到的操作：檔案管理、文字編輯、搜尋、PC 端的檔案歷史與快照（含 diff 與還原）、序列埠主控台紀錄。連線方式可以是 SSH、本機 shell，或單純的序列埠主控台。入口有三個：桌面應用程式、供一般瀏覽器使用的本機網頁伺服器，以及 MCP 伺服器。

Target 不需要安裝任何東西。裝置缺少某個工具（`stat`、`base64`、`find`、`grep`、雜湊工具等）時，由 PC 以基本命令補上，而不是回報不支援。各文件的範圍見 [README](../README.md)；驗證範圍見 [testing.md](testing.md)。

本文為繁體中文。同目錄下 `api.md`、`history.md`、`mcp.md` 等為英文。

## 元件

| 目錄 | 內容 |
| --- | --- |
| `crates/core` | Rust 核心：操作、source、target、transport、檔案傳輸、歷史、自訂 App 與 HTML App 的儲存。不依賴 Tauri 或桌面 UI |
| `crates/mcp` | 獨立的 stdio MCP 伺服器，使用同一個核心 |
| `crates/service` | 與前端無關的後端，桌面與網頁伺服器共用：狀態、裝置 session 登錄、命令分派（`Service::dispatch`）、檔案工作、歷史、主控台紀錄、設定、自訂／HTML／網頁 App，以及同一個設定資料夾只允許一個前端的鎖（`front-end.lock`）。經 `Host` trait（送出事件、詢問是否）與前端溝通。不依賴 Tauri |
| `crates/web` | 本機網頁伺服器 `shell-projection-web`：只綁 `127.0.0.1` 的 HTTP 與一條經驗證的 WebSocket、存取 token、單一控制分頁、結束流程。內嵌建置好的 UI（`dist-web`）。使用方式與安全模型見 [web.md](web.md)（英文） |
| `src-tauri` | Tauri 桌面應用程式：IPC、原生對話框與選單、網頁 App 視窗、結束確認；其餘命令交給 `crates/service` |
| `src/renderer` | UI（原生 JavaScript），兩個前端共用；`transport-web.js` 只供網頁伺服器 |

## 操作層

```text
桌面 UI（Tauri IPC）、瀏覽器 UI（WebSocket）或 MCP 工具
  ├─ ReadSource  ── implementation.read[operation]  ── target
  └─ WriteSource ── implementation.write[operation] ── target
                                                        │
                                              Shell target（POSIX）
                                                        │
                                              Local / SSH / Serial transport
```

- 讀取與修改是不同的 enum（`ReadOperation`、`WriteOperation`），由不同的 source 執行。每個操作各自綁定 `{ target, execute }`。
- 路由與契約見 [drivers.md](drivers.md) 與 [api.md](api.md)；`crates/core/src/operations.rs` 是實作。
- 一般操作不把檔名當成 Shell 片段處理；路徑與參數由 Rust 端做 quoting。
- 每個請求帶有 session ID 與 generation。重新連線會產生新的 generation，舊請求不會被轉送到新連線。

## 能力偵測與替代

連線時 `ShellTarget::probe` 實際試用 target 的工具，`crates/core/src/capability.rs` 為每個操作選定一種策略：`native`、`shellFallback`、`hostEmulated` 或 `unsupported`。`system.info`、能力查詢與實際執行讀的是同一份結果。替代做法在 `substitute.rs`。最低需求、各替代的精度與限制見 [drivers.md](drivers.md#能力替代capability-substitution)。

## Transport

| Transport | 實作 | 說明 |
| --- | --- | --- |
| Local | `transport/local.rs` | 在本機啟動 `/bin/sh -c`；本機 driver 目前只支援 macOS |
| SSH | `transport/ssh.rs` | `ssh2`（libssh2）。先驗證主機 SHA-256 指紋才驗證身分；一般命令與互動 PTY 使用不同 channel。沒有使用 SFTP |
| Serial | `transport/serial/` | 單一命令佇列；命令與資料以短、帶校驗的框分段上傳並逐段確認，每個命令最多執行一次 |

Serial 需要使用者已登入 shell。桌面在使用者按下「Logged In — Enable Serial GUI」後探測裝置；MCP 不處理登入，只接管已登入的 shell。GUI 模式與互動終端互斥。細節（獨占開啟、失敗分級、重新開機處理、已知限制）見 [drivers.md](drivers.md) 的「Serial 細節」。

連線中斷或逾時而無法確認結果時，回報結果未知。修改操作不會在重連後自動重送。

## 前端與傳輸層

三個入口共用同一組操作；UI 的兩個前端共用 `crates/service`：

```text
renderer ── bridge.js ── transport ──┬─ Tauri IPC ───── src-tauri/src/main.rs（原生命令）──┐
                                     └─ WebSocket ───── crates/web/src/rpc.rs（網頁命令）──┴─ Service::dispatch
```

- `src/renderer/bridge.js` 是 renderer 唯一送出命令的地方。傳輸層是它使用的物件：預設是 Tauri IPC；網頁伺服器提供的 `index.html` 會在 `bridge.js` 之前載入 `transport-web.js`，由它定義 `window.projectionTransport`（一條經驗證的 WebSocket 傳送請求、事件與詢問，並以頁面內的對話框取代原生選擇器）。桌面的套件不含 `transport-web.js`。命令的准入、語言切換暫停、終端機寫入順序與錯誤對應都留在 `bridge.js`，兩個前端相同。
- 每個前端各有一個路由：`src-tauri/src/main.rs` 與 `crates/web/src/rpc.rs`。與前端有關的命令（`language-set`、`finish-exit`、`choose-key`、`device-pick-files`、`device-pick-folder`、`custom-import`、`custom-export`、`webapps-*`）在各自的路由處理（網頁版以頁面內的選擇器、`window.open` 取代，或明確拒絕）；其餘交給 `Service::dispatch`。網頁版另有只存在於該傳輸層的命令（`pc-list`、`web-htmlapp-url`）。
- `scripts/check-frontend-commands.cjs`（`npm test` 的一部分）確認 renderer 能送出的每個命令，都由 `crates/service` 處理，或同時出現在兩個路由；事件主題與 `Event::topic` 一致；`transport-web.js` 自己送出的命令存在於網頁路由。新增命令時，兩個前端都必須能路由它。
- 兩個前端共用設定資料夾，以 `crates/service` 內的 `front-end.lock` 保證同時只有一個執行；MCP 不取這個鎖。

網頁伺服器的細節（安全模型、單一控制分頁、斷線行為、與桌面的差異）見 [web.md](web.md)。

## 桌面

桌面維護以連線設定 ID 為鍵的 session 登錄（`crates/service/src/devices.rs`）。每個 session 有獨立的 driver、寫入佇列與遞增的 generation，同時可以有多個本機、SSH 與 Serial session。Serial 連線的每個 shell 各有自己的 generation：接管（啟用 GUI 模式）、shell 消失（重新開機、登出）與回到主控台時，同一個 driver 與寫入佇列以新的 generation 重新登錄，前一個登入發出的參照（例如外部編輯副本）就此失效。同一個連線設定同時只允許一個連線動作（其餘回報「正在連線，請稍候」）；不同裝置的連線互不等待，慢的 SSH 連線或尚未回答的主機指紋確認不會擋住其他裝置。程式結束開始後不再建立新的連線。`device-request` 需要 profile ID 與 generation；請求在分派前、完成後都會檢查，寫入在取得 session 寫入鎖之後再檢查一次。

`src/renderer/device-apps.js` 為每個裝置建立各自的工具視窗，每個視窗保留自己的檔案列表、編輯器緩衝、命令輸出與終端機。焦點只影響共用啟動器要開哪個裝置，不會改變既有視窗的目標。關閉視窗不中斷連線；明確中斷只影響所選裝置；結束程式時中斷全部連線。PTY 事件帶有 profile ID 與 generation，只送給受信任的主視窗。桌面沒有「目前裝置」的 IPC：每個裝置請求都指明 profile ID 與 generation。

桌面中的每個 session 也會附上檔案歷史（`crates/service/src/history.rs`）；序列埠 session 另有主控台紀錄（`crates/service/src/console_log.rs`，見 [console-log.md](console-log.md)）。

## MCP

`crates/mcp` 建立自己的 session，不沿用桌面的登入狀態，也不連到執行中的桌面。工具與範例見 [mcp.md](mcp.md)；操作的描述格式見 [operation-interface.md](operation-interface.md)。MCP 與桌面使用相同的 v1 請求封裝與錯誤碼。

## 檔案歷史

每次經由 session 的寫入，PC 會在寫入前後記錄內容，並提供版本列表、diff、快照與還原。實作在 `crates/core/src/history/`，桌面與 MCP 共用同一個儲存目錄。細節與限制見 [history.md](history.md)。

## PC 端的桌面功能

以下功能只在 PC 上運作，不經過 Target 的 `ReadSource`／`WriteSource`。

**網頁應用。** `WebAppStore` 讀寫本機入口，設定存於 `web-apps.json`。每個入口對應一個 `webapp-{uuid}` 原生視窗；建立與設定修改序列化。開啟已存在的視窗只還原並聚焦；更新與移除需先關閉視窗。外部 WebView 不嵌入主桌面的 DOM，沒有 Tauri capabilities，也不會收到連線或終端機事件。只允許 HTTP／HTTPS 導覽，新分頁連結轉到同一視窗。網頁資料使用系統 WebView 的預設儲存區，與入口的生命週期分開。

**自訂 App。** 宣告式 App，核心在 `crates/core/src/custom_apps.rs`：定義驗證、版本化保存、獨立的 `AppReadSource`／`AppWriteSource` 與具名 target 路由。執行時重新驗證定義，檢查參數、連線設定 ID 與 session generation。Renderer 只建立本地 DOM 元件，不執行定義中的 HTML 或 JavaScript。格式與限制見 [custom-apps.md](custom-apps.md)。

**使用設定。** `AppStateStore` 將每個 App 的 target 綁定、一般欄位值與更新設定存為 `app-state.json`，與可匯出的定義分開。敏感欄位不保存。保存採 0600 暫存檔、sync 與 rename；檔案損壞時不覆寫。離開程式時，Rust 發出 `flush-settings`，UI 等設定寫入完成再回覆；寫入失敗則取消離開。

**HTML App。** 由 MCP 安裝的 HTML／CSS／JavaScript App，見 [html-apps.md](html-apps.md)。

連線設定 ID 由端點資訊雜湊產生（SSH：主機、port、使用者；Serial：路徑與鮑率），舊的設定檔會自動補上 ID。

## 已知限制

完整清單見 [README](../README.md#known-limitations)。與設計直接相關的有：

- 檢查與替換之間不是原子操作；沒有跨程序的鎖。
- 在沒有雜湊工具的裝置上，大型檔案的簽章只有 metadata。
- 處理中的請求遇到裝置重新開機時，結果可能未知。
