# Serial console log retention / 序列埠主控台紀錄

A device's boot messages and its last kernel error disappear on reset. The attached PC keeps them.

- Every serial session appends its console output to `<app data>/serial-logs/<profile-id>.log` (macOS: `~/Library/Application Support/<app identifier>/serial-logs/`). One file per device; the directory is mode `0700`, files `0600`.
- Each connection starts with a header line (`===== session start <UTC ISO-8601> | <label> | <port> | <baud> baud =====`), so separate boots are distinguishable.
- Each output line starts with a `[UTC timestamp]` prefix. Prefixes are inserted only at a line boundary, never inside a line, so partial lines and escape sequences split across reads are not corrupted. Nothing is stripped: ANSI escape sequences and carriage returns are kept as received.
- Size cap 5 MiB per file; when exceeded the file is renamed to `<profile-id>.log.1` (one rotated file kept, replacing any older one). A chunk larger than the remaining space is split across rotations, so no log file exceeds the cap.
- Writes happen on a dedicated thread behind a bounded queue (1024 chunks). Terminal delivery never waits on disk. Under overload chunks are dropped and a `[console log: N chunk(s) dropped under load]` line is written; a write error produces one notice and is then ignored.
- In the serial terminal window, **Console log** opens a read-only view of the last 256 KiB with **Refresh**, **Clear** (asks for confirmation; deletes the log and rotated file), **Reveal in Finder**, and a **Keep console log** switch (default on; stored as `serialConsoleLog` in `desktop-settings.json`).
- Only serial sessions are logged. SSH and local terminals are not.

## Known limitation

The stream stops while Serial GUI mode owns the port, so the log covers console phases only; it resumes after **Back to Console** or an automatic return to the console (device reboot or logout). Output sent before the connection is registered in the app (the first moments after opening the port) may be missed.

## Privacy

The log can contain anything the device prints, including secrets echoed during login or in kernel messages. It is stored only on this PC, with owner-only permissions, and is never sent anywhere. Use **Clear** or turn off **Keep console log** if that is unsuitable.

## 繁體中文

序列埠裝置重置後，開機訊息與最後的核心錯誤會消失，由連接的 PC 保留。每個裝置一個檔案：`serial-logs/<profile-id>.log`（目錄 0700、檔案 0600），每次連線寫入含 UTC 時間的標頭，每行輸出加 UTC 時間前綴（僅加在行首，不破壞跳脫序列；不移除 ANSI 序列）。單檔上限 5 MiB，超過時輪替為 `.log.1`（僅保留一份）。寫入在獨立執行緒進行，負載過高時丟棄並記錄。在序列埠終端視窗按「主控台紀錄」可唯讀檢視最後 256 KiB，並可重新整理、清除（需確認）、在 Finder 顯示，或關閉「保留主控台紀錄」（預設開啟）。

限制：Serial GUI 模式期間串流停止，因此只涵蓋主控台階段；「回到主控台」或裝置重新開機／登出後自動回到主控台時會繼續記錄。紀錄可能包含裝置印出的任何內容（含機敏資訊），僅儲存在本機、權限 0600，不會傳送到任何地方。
