# Shell Projection

讓只有 CLI 的 Embedded Linux／Headless Linux 裝置，在 PC 上呈現可操作的圖形工作環境。

PC 透過 SSH、Serial 或其他連線執行遠端 Shell 命令，取得 Target 的實際狀態，再轉換成桌面、檔案管理器、文字編輯器、程式啟動器與工作管理員。GUI 與操作邏輯都在 PC；檔案、程序與命令執行都在 Target。

本文記錄整體設計與後續驗收目標。現階段已實作 Rust＋Tauri GUI、獨立 ReadSource／WriteSource，以及可逐項指定 target 的 implementation；Rust 本機 Mac driver 已完成測試。最新功能與驗證範圍以根目錄 README 為準。

## 核心原則

- Target 維持 Headless；基礎功能不要求安裝 GUI、Desktop Environment、Python、Node.js 或專用常駐服務。
- 使用 Target 已具備且經偵測可用的 Shell 與命令；不假設 GNU 工具或完整發行版。
- UI 呈現實際讀取的遠端狀態。尚未取得、讀取失敗與斷線都要明確表示，不能用假資料補齊。
- 操作沿用登入帳號的權限。權限不足時顯示原因，不自動提權。
- 依連線與裝置能力開放功能，缺少工具時降級或停用，並提供具體原因。
- 第一階段以單一 Target 與 SSH 為範圍；Serial 共用操作語意，但需要獨立的協定處理。

## 使用者操作與遠端行為

| GUI | 遠端行為 | 邊界 |
| --- | --- | --- |
| 桌面 | 列出設定的遠端目錄，預設嘗試 `$HOME/Desktop` | 目錄不存在時提供選擇，不擅自建立 |
| 檔案管理器 | 列目錄、讀取屬性、建立目錄、重新命名、刪除與傳輸 | 支援隱藏檔與符號連結；寫入後重新讀取狀態 |
| 文字編輯器 | 下載或讀取檔案，在 PC 編輯後寫回 | 偵測二進位、大型檔案與外部修改；避免直接截斷原檔 |
| 程式啟動器 | 在指定工作目錄執行遠端命令 | 顯示 stdout、stderr 與結束狀態；第一階段聚焦前景 CLI 程式 |
| 工作管理員 | 讀取可用的程序資訊，向選定程序發送 signal | 終止前確認程序身分；不把 PID 視為永久識別碼 |
| 終端機 | 提供互動式 Shell | 與供 GUI 解析的命令通道分離 |

`ls ~/Desktop`、`cat file`、`./program` 是操作概念的例子，正式實作需要處理路徑、錯誤、資料格式與不同工具版本，不能直接拼接使用者輸入。

程式啟動器不會自動重建任意遠端應用程式的 GUI。TUI 程式由終端機呈現；需要圖形顯示服務的應用程式另列擴充需求。

## 架構

```mermaid
flowchart TB
    UI[PC GUI：桌面／檔案／編輯器／程序／終端機]
    Operations[Rust 操作層：ReadSource／WriteSource、target 路由與衝突處理]
    State[PC 狀態層：快照、更新時間、錯誤與快取]
    Adapter[PC 裝置適配層：能力偵測、命令生成、結果解析]
    SSH[SSH Transport]
    Serial[Serial Transport：後續階段]
    Target[Target：既有 Shell、命令與檔案系統]
    UI --> Operations
    Operations --> Adapter
    Adapter --> SSH
    Adapter --> Serial
    SSH --> Target
    Serial --> Target
    Adapter --> State
    State --> UI
```

### 操作層

GUI 透過獨立 ReadSource／WriteSource 呼叫 `files.list`、`files.read`、`files.write`、`programs.run`、`processes.list` 等抽象操作。Implementation 為每個 operation 定義 `{ target, execute }`，讀取與修改可選用不同 target。各操作在 PC 端檢查輸入與能力，再由適配層轉成命令或檔案傳輸。

一般 GUI 操作與使用者主動輸入的 Shell 命令分開。對一般操作統一處理 Shell quoting、前導 `-`、特殊字元、工作目錄與環境變數，禁止把檔名當成可執行的 Shell 片段。

### 裝置適配與能力偵測

連線後建立能力快照，包括登入帳號、HOME、Shell、可用命令、工具支援的選項、檔案傳輸方式及程序資訊來源。實際探測結果決定可用策略，不以作業系統名稱推測能力。

檔案操作優先考慮經偵測可用的結構化檔案傳輸介面；例如 SSH 連線另行確認是否提供 SFTP。否則選用經驗證的 Shell 策略。不要解析供人閱讀的 `ls -l` 作為通用目錄資料格式，也不要假設每台 Target 都能執行 JSON 編碼工具。

檔名可能包含空白、換行或不是有效 UTF-8。目錄列舉需使用可明確分隔的格式，並保留原始名稱識別資料；不能保真時，停用相關操作並說明限制。命令模板、解析器與能力條件應成套管理。

### Transport

SSH 與 Serial 共用操作結果模型，但不假設它們具有相同的通道能力。

- SSH：分離非互動命令、互動 PTY 與可用的檔案傳輸。驗證主機金鑰，主機身分改變時停止連線並要求使用者處理。
- Serial：先處理登入、echo、行尾、提示符與命令完成標記。首版採單一序列命令佇列；提示符本身不作為可靠的完成判據。
- Serial 的大量資料、二進位傳輸及互動程式會影響命令通道，須等相應能力建立後再開放，不能預設與 SSH 功能對等。
- 每次操作回傳操作 ID、來源 Target、輸出、可判定的結束狀態、時間與錯誤。連線中斷或逾時而無法確認結果時，回報「結果未知」。

PC 停止等待不代表遠端程序已停止。取消執行需要明確的遠端程序追蹤策略；不安全的寫入或啟動命令不可在重連後自動重試。

### 狀態同步

MVP 採按需讀取與有限輪詢，寫入成功後刷新受影響的目錄或檔案。各視圖記錄取得時間、載入狀態與錯誤；斷線後保留的快照標示為過期。

輪詢集中排程，限制併發與輸出大小。切換目錄、切換 Target 或重連後，舊請求的結果不能覆蓋新視圖。不要求 Target 安裝檔案監看服務。

## SSH MVP 的建議範圍

1. 連線設定、主機金鑰確認、登入、能力偵測、斷線與手動重連。
2. 遠端目錄瀏覽、導覽、檔案屬性與明確的錯誤呈現。
3. 小型文字檔讀取、編輯與儲存；保存前檢查外部修改。
4. 遠端 CLI 程式啟動，呈現輸出與結束狀態。
5. 程序清單與經確認的終止操作。
6. 將指定目錄映射成桌面入口，與檔案管理器共用真實資料。

第一個可執行里程碑以「SSH 連線 → 列出遠端目錄 → 開啟文字檔 → 安全儲存 → 重新讀取驗證」為完整流程，之後增加程式與程序操作。

儲存策略應先寫入同目錄暫存檔，確認內容與必要的屬性後再替換。必須明定符號連結、權限、擁有者與失敗清理行為；無法安全完成時回報失敗。僅以修改時間與大小偵測衝突存在限制，需依能力加入內容驗證。免 agent 的檢查再替換仍可能有競態，不能宣稱具備跨程序的交易保證。

## 驗收條件

- 在不安裝專用 agent 的測試 Target 上，完成第一個端到端里程碑。
- 檔名中的空白、引號、Shell 特殊字元與前導 `-` 不造成誤操作或命令注入；無法支援的名稱明確停用操作。
- 區分空目錄、目錄不存在、權限不足、解析失敗與連線中斷。
- 外部修改檔案時，編輯器阻止無提示的覆寫並讓使用者處理衝突。
- 中斷寫入、命令逾時或斷線時，不誤報成功，不自動重播修改操作。
- GUI 反映遠端的實際變化，並標示資料取得時間與過期狀態。
- 至少用一種一般 Linux 環境及一種受限 BusyBox 環境驗證能力偵測與降級；支援範圍以驗證結果為準。

## 後續範圍

- Rust＋Tauri 已選定；macOS 以外的 PC 平台仍待建置與驗證。
- 第一台測試 Target 的 Shell、工具集與 SSH／SFTP 能力。
- Serial 的優先順序、登入流程與傳輸需求。
- 背景程式、斷線後程序生命週期、互動終端機與大型檔案的後續範圍。

實作可採原生桌面應用，或使用桌面容器搭配 Web UI。若採 Web UI，SSH／Serial 與憑證管理由 PC 本機後端負責，前端只透過受控的操作介面呼叫。

## PC 網頁應用

網頁應用是 PC 的桌面功能，與 Target 的 `ReadSource`／`WriteSource` 路由分開。`WebAppStore::read` 讀取本機入口，`save`／`remove` 負責驗證與原子更新；設定單獨放在 `web-apps.json`，不污染連線設定。原生 `webapps-*` 操作在 Target session 查找前路由，因此可在離線桌面使用。

每個入口有穩定 UUID，對應 `webapp-{uuid}` 原生 WebviewWindow；建立和設定修改序列化。開啟已存在的視窗只還原並聚焦；更新與移除需先關閉視窗。外部視窗關閉不觸發主桌面退出確認，不中斷 Target。主桌面關閉則沿用未儲存／連線確認後結束整個程序。

外部 WebView 不嵌入主桌面的 DOM，不授予 capabilities、不注入桌面 bridge 或測試腳本。IPC 驗證主視窗 label 與本機來源；連線、終端機事件限定發送至 main。HTTP／HTTPS 導覽由 Rust 檢查；新分頁連結轉到同一視窗，避免建立未配置的彈出視窗。原生網頁選單只操作聚焦的外部視窗。網頁資料使用系統 WebView 的預設持久化儲存區；網頁入口與網站資料的生命週期分開。

## 單人自訂 App

目前範圍為本機管理的宣告式 App，沒有 Agent／MCP 或多使用者系統。核心位於 `crates/core/src/custom_apps.rs`：定義驗證、版本化保存、獨立 `AppReadSource`／`AppWriteSource` 與具名 target 路由。固定內建 operations 保留原有 enum；自訂操作以 App 定義內的名稱解析，不擴張既有 driver enum。

Tauri 的 `custom-*` 指令仍經既有主視窗／來源檢查。儲存與匯入只處理資料，試跑由使用者啟動。執行時重新驗證已保存版本或草稿，檢查參數與 session generation，從 runtime 別名綁定解析 transport。已連線 target 的修改共用 session 寫入鎖；本機自訂 target 單獨存在，不會因 SSH 斷線變成另一個目標。

Renderer 的 `CustomRuntime` 只建立本地 DOM 元件，不執行定義中的 HTML／JavaScript。App 視窗動態加入既有視窗管理器，支援 Dock、切換、縮放與關閉。視窗／表單／連線變動時標記資料過期；輪詢只讀，修改後依 action 刷新指定來源。Schema 與行為細節見 [自訂 App](custom-apps.md)。

### App 使用設定與連線識別

`AppStateStore` 將每個 App 的固定連線綁定、一般欄位值與更新設定保存為 `app-state.json`，與可匯出的 App 定義分離。保存與還原均按目前定義過濾欄位；型別變更或敏感欄位不還原。定義修訂後停用自動讀取，操作結果與 session generation 不持久化。保存採 0600 暫存檔、sync 與 rename，限制檔案大小，損壞時不覆寫原檔。

`ConnectionStore` 以端點資訊雜湊生成固定 ID，並為舊設定補上 ID；session 記錄該 profile ID。每次自訂 App 執行同時驗證 profile ID 與 session generation，不接受會隨目前連線變動的 `connected` 別名。UI 列出已保存的連線，保留離線選擇並等待相同 ID 再次連接。

Renderer 將使用設定修改依序提交並顯示保存狀態。退出時 Rust 發送限定 main 的 `flush-settings`，UI 等待使用設定提交完成，再以受主視窗驗證的 `finish-exit` 回覆；保存失敗取消退出。此握手只處理使用設定，未儲存的 App 定義與遠端文字仍沿用原有確認流程。


## Device apps and concurrent sessions

The PC owns a session registry keyed by stable connection profile ID (`src-tauri/src/devices.rs`). Each session has an independent driver, write queue, and monotonically allocated generation. `device-request` requires both the profile ID and generation. Requests are checked before dispatch and after completion; writes check again after acquiring the session write guard. Reconnection cannot redirect an old request to a new connection.

`src/renderer/device-apps.js` creates per-device tool windows on the shared desktop. Each runtime retains its own files, editor buffer, command output, and terminal. Focus affects which device a shared launcher opens, but never changes the target of an existing window. Closing a window leaves the connection alive. Explicit disconnect affects only the selected device; quitting disconnects all sessions. Dirty editor state is aggregated for exit confirmation.

PTY events carry the profile ID and generation and are emitted only to the trusted main desktop. Custom apps obtain a map of connected profile IDs to generations and resolve each operation against its bound session. The older single-session IPC interface remains for compatibility; it is not used to route device-app operations.

`npm run test:devices` exercises the native UI against two independent Docker OpenSSH containers plus the local Mac, including cross-device isolation, reconnect rejection, and window lifecycle behavior.
