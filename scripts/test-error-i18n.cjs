'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
let locale = 'zh-TW';
const context = vm.createContext({uiLocale: () => locale});
vm.runInContext(fs.readFileSync(path.join(__dirname, '../src/renderer/error-i18n.js'), 'utf8'), context);
const translate = (message, code) => context.localizeError(message, code);
const original = 'CONFLICT: 檔案已被其他程序修改。請重新開啟並合併变更後再儲存。';
assert.equal(translate(original, 'CONFLICT'), original, 'Traditional Chinese stays byte-for-byte unchanged');
locale = 'en';
assert.equal(translate(original, 'CONFLICT'), 'CONFLICT: Another process changed this file. Reopen it and merge your changes before saving.');
assert.equal(translate('SSH 驗證失敗'), 'SSH authentication failed.');
assert.equal(translate('STALE_SESSION: 裝置未連線'), 'STALE_SESSION: The device is not connected.');
assert.equal(translate('INVALID_REQUEST: 需要有效的絕對路徑'), 'INVALID_REQUEST: A valid absolute path is required.');
assert.equal(translate('INVALID_REQUEST: 多個來源會貼到同一個目的項目；請改用重新命名'), 'INVALID_REQUEST: Several sources would be pasted to the same destination item. Choose Rename instead.');
assert.equal(translate('INVALID_REQUEST: 無法確認各目的項目是否為不同項目；請改用重新命名'), 'INVALID_REQUEST: Could not confirm that the destination items are different entries. Choose Rename instead.');
assert.equal(translate('CONFLICT: 此工作已重試過'), 'CONFLICT: This job has already been retried.');
assert.equal(translate('CONFLICT: 只有失敗或已取消的工作可以重試'), 'CONFLICT: Only a failed or cancelled job can be retried.');
assert.equal(translate('無法確認目的位置與來源在裝置上是否為同一位置'), 'Could not confirm on the device whether the destination and the source are the same location.');
assert.equal(translate('LIMIT_EXCEEDED: 最多同時執行 4 個檔案工作'), 'LIMIT_EXCEEDED: At most 4 file jobs can run at once.');
assert.equal(translate('LIMIT_EXCEEDED: 單檔上限 64 GiB'), 'LIMIT_EXCEEDED: Each file may be at most 64 GiB.');
assert.equal(translate('命令失敗 (137)'), 'The command failed (exit status 137).');
assert.equal(translate('INVALID_REQUEST: files.install 不接受欄位 expectedSha256'), 'INVALID_REQUEST: files.install does not accept the field expectedSha256.');
assert.equal(translate('寫入不完整，未建立檔案'), 'The write was incomplete, so the file was not created.');
assert.equal(translate('Serial 傳輸重試次數已用盡：Target shell 對中斷與同步探測都沒有回應（可能有程式正在讀取主控台輸入），已關閉連線'), 'Serial transfer retries were exhausted: the device shell answered neither interrupts nor synchronization probes (a program may be reading the console). The connection was closed.');
assert.equal(translate('Target 缺少 base64、od 或 hexdump，無法啟用 Serial GUI 模式'), 'The device has none of base64, od or hexdump, so serial GUI mode cannot be enabled.');
assert.equal(translate('Serial 命令逾時，已中斷命令'), 'The serial command timed out and was interrupted.');
assert.equal(translate('Serial 逾時或中斷，結果未知；已關閉連線：serial link closed'), 'Serial communication timed out or was interrupted. The connection was closed; the result is unknown.\nOriginal diagnostic: serial link closed');
assert.equal(translate('port 數值無效'), 'Invalid numeric value for port.');
assert.equal(translate('INVALID_REQUEST: 請輸入三位八進位權限（含 setuid/setgid/sticky 時為四位），例如 644、755 或 4755'), 'INVALID_REQUEST: Enter three octal permission digits (four with setuid, setgid or sticky), such as 644, 755 or 4755.');
assert.equal(translate('Serial 傳輸錯誤過多，操作未完成也未執行命令；連線仍可使用，請重試'), 'Too many serial transfer errors. The operation did not complete and no command ran. The connection is still usable; try again.');
assert.equal(translate('Serial 傳輸錯誤過多，命令結果未知；連線仍可使用，請先查證再重試'), 'Too many serial transfer errors. The command result is unknown. The connection is still usable; check the device before retrying.');
assert.equal(translate('Serial 命令已執行，但輸出未能完整取回；連線仍可使用'), 'The serial command ran, but its output could not be retrieved completely. The connection is still usable.');
assert.equal(translate('Serial 命令的執行紀錄在 Target 上遺失，結果未知，未重新執行；已返回主控台模式，請先查證再重試'), 'The record of whether the serial command ran was lost on the device. The result is unknown and the command was not sent again. Returned to console mode; check the device before retrying.');
assert.equal(translate('Target shell 已登出或被取代，已返回主控台模式；請重新登入後再啟用 Serial GUI'), 'The device shell was logged out or replaced. Returned to console mode; log in again, then enable serial GUI mode.');
assert.equal(translate('Target 暫存目錄無法寫入執行編號，命令未執行；連線仍可使用'), 'The device staging directory could not record the run ID, so the command did not run. The connection is still usable.');
assert.equal(translate('Target 正在開機，未送出任何輸入；請等開機完成並登入 shell 後再啟用 Serial GUI'), 'The device is still booting, so nothing was sent to it. Wait for the boot to finish and log in to the shell, then enable serial GUI mode.');
assert.equal(translate('Target 已重新開機或回到登入提示，已返回主控台模式；請重新登入後再啟用 Serial GUI'),'The device rebooted or returned to a login prompt. Returned to console mode; log in again, then enable serial GUI mode.');
assert.equal(translate('Serial GUI 模式使用中，主控台暫停；請先回到主控台'), 'Serial GUI mode is active and the console is paused. Return to the console first.');
assert.equal(translate('Serial 連接埠正由另一個 Shell Projection 程序使用'), 'The serial port is in use by another Shell Projection process.');
assert.equal(translate('Serial 連接埠正由另一個 Shell Projection 程序使用（PID 4242）'), 'The serial port is in use by another Shell Projection process (PID 4242).');
const stagingDir = '/tmp/.shell-projection-serial-abcdefgh';
const fullStaging = translate(`Target 暫存目錄無法寫入（空間不足？）：${stagingDir}（可用 12 KiB）；已清除本次暫存檔，連線仍可使用`);
assert.equal(fullStaging, `Cannot write to the device staging folder (out of space?): ${stagingDir} (12 KiB free). The staged files were removed; the connection is still usable.`);
assert.equal(translate(fullStaging), fullStaging, 'staging error is idempotent');
assert.equal(translate(`Target 暫存目錄無法寫入（空間不足？）：${stagingDir}（可用空間未知）；已清除本次暫存檔，連線仍可使用`), `Cannot write to the device staging folder (out of space?): ${stagingDir} (free space unknown). The staged files were removed; the connection is still usable.`);
const ranFull = translate(`Serial 命令已執行，但輸出無法寫入 Target 暫存目錄（空間不足？），未取回輸出：${stagingDir}（可用 12 KiB）；已清除本次暫存檔，連線仍可使用`);
assert.equal(ranFull, `The serial command ran, but its output could not be written to the device staging folder (out of space?) and was not retrieved: ${stagingDir} (12 KiB free). The staged files were removed; the connection is still usable.`);
assert.equal(translate(ranFull), ranFull, 'output-copy error is idempotent');
assert.equal(translate(`Serial 命令已執行，但輸出無法寫入 Target 暫存目錄（空間不足？），未取回輸出：${stagingDir}（可用空間未知）；已清除本次暫存檔，連線仍可使用`), `The serial command ran, but its output could not be written to the device staging folder (out of space?) and was not retrieved: ${stagingDir} (free space unknown). The staged files were removed; the connection is still usable.`);
const fullUncleared = translate(`Target 暫存目錄無法寫入（空間不足？）：${stagingDir}（可用 12 KiB）；未能確認已清除本次暫存檔，連線仍可使用`);
assert.equal(fullUncleared, `Cannot write to the device staging folder (out of space?): ${stagingDir} (12 KiB free). Could not confirm that the staged files were removed; the connection is still usable.`);
assert.equal(translate(fullUncleared), fullUncleared, 'uncleared staging error is idempotent');
assert.equal(translate(`Target 暫存目錄無法寫入（空間不足？）：${stagingDir}（可用空間未知）；未能確認已清除本次暫存檔，連線仍可使用`), `Cannot write to the device staging folder (out of space?): ${stagingDir} (free space unknown). Could not confirm that the staged files were removed; the connection is still usable.`);
assert.equal(translate(`Serial 命令已執行，但輸出無法寫入 Target 暫存目錄（空間不足？），未取回輸出：${stagingDir}（可用 12 KiB）；未能確認已清除本次暫存檔，連線仍可使用`), `The serial command ran, but its output could not be written to the device staging folder (out of space?) and was not retrieved: ${stagingDir} (12 KiB free). Could not confirm that the staged files were removed; the connection is still usable.`);
assert.equal(translate(`Serial 命令已執行，但輸出無法寫入 Target 暫存目錄（空間不足？），未取回輸出：${stagingDir}（可用空間未知）；未能確認已清除本次暫存檔，連線仍可使用`), `The serial command ran, but its output could not be written to the device staging folder (out of space?) and was not retrieved: ${stagingDir} (free space unknown). Could not confirm that the staged files were removed; the connection is still usable.`);
assert.equal(translate('UNSUPPORTED_OPERATION: 此裝置不支援 files.search。內容搜尋需要 grep'), 'UNSUPPORTED_OPERATION: This device does not support files.search. Content search requires grep on the device.');
assert.equal(translate('UNSUPPORTED_OPERATION: 此裝置不支援 files.chunk。缺少 dd，且缺少 tail 或 head'), 'UNSUPPORTED_OPERATION: This device does not support files.chunk. The device has no dd, and lacks tail or head.');
assert.equal(translate('UNSUPPORTED_OPERATION: 此裝置不支援 files.read。請先登入並啟用 Serial GUI 模式'), 'UNSUPPORTED_OPERATION: This device does not support files.read. Log in and enable serial GUI mode first.');
assert.equal(translate('UNSUPPORTED_OPERATION: 此裝置不支援 files.read。裝置尚未完成探測'), 'UNSUPPORTED_OPERATION: This device does not support files.read. The device has not been probed yet.');
assert.equal(translate('UNSUPPORTED_OPERATION: 此裝置不支援 files.chmod。缺少必要工具 chmod'),'UNSUPPORTED_OPERATION: This device does not support files.chmod. The device lacks the required tool chmod.');
assert.equal(translate('裝置缺少 grep；內容搜尋改由 PC 進行。Serial 連線較慢，每次最多讀取 64 KiB'), 'The device has no grep; content search runs on the PC. The serial link is slow, so at most 64 KiB is read per search.');
assert.equal(translate('UNSUPPORTED_OPERATION: 無法以內容驗證目的檔案是否已變更（裝置缺少雜湊工具且檔案超過 PC 端雜湊上限）；請改用重新命名或略過'), 'UNSUPPORTED_OPERATION: Cannot verify by content whether the destination file changed (the device has no hashing tool and the file exceeds the PC-side hashing limit). Choose rename or skip instead.');
// History restores (crates/core/src/history): messages naming a path, and the parent re-test of the file writes.
assert.equal(translate('CONFLICT: 上層目錄已變更（例如已換成符號連結），未進行變更'), 'CONFLICT: A parent directory has changed (for example, it was replaced by a symbolic link). Nothing was changed.');
assert.equal(translate('INVALID_REQUEST: parents 無效'), 'INVALID_REQUEST: Invalid parents.');
assert.equal(translate('UNSUPPORTED_OPERATION: 缺少必要工具 readlink'), 'UNSUPPORTED_OPERATION: The device lacks the required tool readlink.');
const historyPath = '/etc/設定/app.conf';
const stored = translate(`CONFLICT: 歷史：${historyPath} 在目前內容存到 PC 期間已變更，存下的副本不是這次變更要取代的內容；未寫入任何內容`);
assert.equal(stored, `CONFLICT: History: ${historyPath} changed while its current content was being stored on the PC, so the stored copy is not what this change would replace. Nothing was written.`);
assert.equal(translate(stored), stored, 'history error is idempotent');
assert.equal(translate(`歷史：無法計算 ${historyPath} 目前內容的雜湊值來與存到 PC 的副本比對，這次變更將無法復原；未寫入任何內容`), `History: the current content of ${historyPath} could not be hashed to compare it with the copy stored on the PC, so this change could not be undone. Nothing was written.`);
const modeNotApplied = translate(`CONFLICT: 歷史：${historyPath} 在還原寫入內容後已變更，未套用記錄的權限`);
assert.equal(modeNotApplied, `CONFLICT: History: ${historyPath} changed after the restore wrote its content, so the recorded mode was not applied.`);
assert.equal(translate(modeNotApplied), modeNotApplied, 'history error is idempotent');
const filename = '/tmp/中文.txt';
const unusualPath = '/tmp/中文.txt\n檔案已被其他程序修改。請重新開啟並合併变更後再儲存。';
assert.equal(translate(`UNSUPPORTED_OPERATION: 無法傳輸符號連結或特殊檔案：${unusualPath}`), `UNSUPPORTED_OPERATION: Symbolic links and special files cannot be transferred: ${unusualPath}`, 'a captured path must not be recursively translated');
const copyFailure = `${original}；本機副本已保留：${filename}`;
const copyExpected = 'CONFLICT: Another process changed this file. Reopen it and merge your changes before saving.\nLocal copy preserved: /tmp/中文.txt';
assert.equal(translate(copyFailure, 'CONFLICT'), copyExpected);
assert.equal(translate(copyExpected, 'CONFLICT'), copyExpected, 'bridge and toast boundaries must be idempotent');
const cleanupFailure = `CANCELLED: 使用者取消工作；暫存項目未能清除：${filename}, /tmp/另一個檔案`;
assert.equal(translate(cleanupFailure), 'CANCELLED: The job was cancelled.\nTemporary items could not be removed: /tmp/中文.txt, /tmp/另一個檔案');
const launchDiagnostic = `無法啟動預設文字編輯器：拒絕開啟 ${filename} (42)`;
assert.equal(translate(launchDiagnostic), `Could not launch the default text editor: 拒絕開啟 ${filename} (42)`, 'native diagnostic tail stays untouched');
assert.equal(translate(translate(launchDiagnostic)), translate(launchDiagnostic));
const unknown = `全新錯誤：${filename} (42)`;
const fallback = translate(unknown, 'CONFLICT');
assert.equal(fallback, `The underlying data has changed. Read it again and resolve the conflict before retrying.\nOriginal diagnostic: ${unknown}`);
assert.equal(translate(fallback, 'CONFLICT'), fallback);
assert.equal(translate('Permission denied (os error 13)'), 'Permission denied (os error 13)');
assert.equal(translate('UNSUPPORTED_OPERATION: Wrong read/write source'), 'UNSUPPORTED_OPERATION: Wrong read/write source');
// Transfers and saves (crates/core file_jobs.rs, target.rs), and transfer job warnings.
assert.equal(translate('CONFLICT: 目的項目可能就是裝置上的來源本身；保留來源'), 'CONFLICT: The destination item may be the source itself on the device. The source was kept.');
assert.equal(translate('CONFLICT: 目的項目可能就是裝置上的來源本身；保留來源；來源仍在暫用名稱：/data/.shell-projection-cut-1f'), 'CONFLICT: The destination item may be the source itself on the device. The source was kept.\nThe source is still under a temporary name: /data/.shell-projection-cut-1f');
assert.equal(translate('CONFLICT: 複製成功，但複本權限未完全套用；保留來源'), 'CONFLICT: Copying succeeded, but the copy did not get all of its permissions. The source was kept.');
assert.equal(translate('未保留 setuid（複本擁有者與來源不同）：/usr/bin/工具'), "setuid was not kept (the copy's owner differs from the source's): /usr/bin/工具");
assert.equal(translate('未保留 setgid（複本群組與來源不同）：/srv/a b'), "setgid was not kept (the copy's group differs from the source's): /srv/a b");
assert.equal(translate('複本權限未完全套用（預期 4755，實際 755）：/mnt/usb/tool'), 'The copy did not get all of its permissions (expected 4755, got 755): /mnt/usb/tool');
assert.equal(translate(translate('複本權限未完全套用（預期 4755，實際 755）：/mnt/usb/工具')), 'The copy did not get all of its permissions (expected 4755, got 755): /mnt/usb/工具');
assert.equal(translate('無法讀取檔案以確認內容未變更；未儲存'), 'The file could not be read to confirm that it is unchanged. Nothing was saved.');
assert.equal(translate('裝置無法限制暫存複本的大小（缺少 head -c、dd 與 ulimit -f）；未儲存'), 'The device cannot limit the size of its temporary copy (it has no head -c, dd or ulimit -f). Nothing was saved.');
// Errors made by the web server (crates/web): a request from a tab without the lease, pc-list failures, native-only commands.
assert.equal(translate('此分頁不是目前的控制分頁', 'PAGE_INACTIVE'), 'This tab is not the tab that controls Shell Projection.');
assert.equal(translate('無法讀取資料夾：No such file or directory (os error 2)', 'OPERATION_FAILED'), 'Could not read the folder: No such file or directory (os error 2)');
assert.equal(translate('無法讀取資料夾：Not a directory (os error 20)'), 'Could not read the folder: Not a directory (os error 20)');
assert.equal(translate('無法讀取資料夾：HOME is not set'), 'Could not read the folder: HOME is not set');
assert.equal(translate('UNSUPPORTED_OPERATION: 不支援的操作', 'UNSUPPORTED_OPERATION'), 'UNSUPPORTED_OPERATION: This operation is not supported.');
const error = Object.freeze({message: original, code: 'CONFLICT'});
translate(error.message, error.code);
assert.equal(error.code, 'CONFLICT', 'stable error codes are never translated');
locale = 'en-US';
assert.equal(translate('找不到工作'), 'The job was not found.');
locale = 'zh-TW';
assert.equal(translate(copyFailure, 'CONFLICT'), copyFailure, 'locale switching must not reuse English output');
// Unfinished cuts name both paths (crates/core file_jobs.rs), and the path
// identity probe (path_identity.rs) can fail: in English every part of the
// message is English, embedded core details included; the paths stay verbatim.
locale = 'en';
const transferDestination = '/裝置/檔案:一\n附註';
const transferSource = '/本機/來源：二';
const identityFailure = '無法在裝置上比對路徑是否為同一項目';
const identityEnglish = 'Could not compare on the device whether the paths are the same entry.';
assert.equal(translate(identityFailure), identityEnglish);
assert.equal(translate('裝置回傳的路徑比對結果無效'), 'The device returned an invalid path comparison result.');
assert.equal(translate('裝置回傳的路徑比對結果不完整'), 'The device returned an incomplete path comparison result.');
assert.equal(translate('INVALID_REQUEST: 無法判定來源裝置的家目錄'), 'INVALID_REQUEST: The home directory of the source device could not be determined.');
const missingCopy = translate(`CONFLICT: 先前寫入的副本已不存在，或已不是檔案或資料夾：${transferDestination}`);
assert.equal(missingCopy, `CONFLICT: The installed copy no longer exists or is no longer a file or folder: ${transferDestination}`);
assert.equal(translate(missingCopy), missingCopy, 'missing-copy error is idempotent');
const where = `目的：${transferDestination}；來源：${transferSource}；原因：`;
const located = `\nDestination: ${transferDestination}\nSource: ${transferSource}\nReason: `;
const notInstalled = 'Could not confirm that the copy was installed. The source was not removed; inspect both paths before trying again.';
const notFinal = 'The copy was installed, but its final permissions could not be verified. The source was not removed.';
const notSeparate = 'Could not confirm that this destination is separate from the other destinations. The source was not removed; inspect both paths before trying again.';
const nativeDiagnostic = 'I/O error: /裝置/診斷 (5)';
const unfinished = [
  [`無法確認副本是否已寫入；來源未刪除，請先檢查兩個路徑再重試。${where}Serial 已中斷`, `${notInstalled}${located}The serial connection is closed.`],
  [`無法確認副本是否已寫入；來源未刪除，請先檢查兩個路徑再重試。${where}Broken pipe (os error 32)`, `${notInstalled}${located}Broken pipe (os error 32)`],
  // An unknown diagnostic stays verbatim after an English explanation, as anywhere else.
  [`無法確認副本是否已寫入；來源未刪除，請先檢查兩個路徑再重試。${where}${nativeDiagnostic}`, `${notInstalled}${located}The operation could not be completed.\nOriginal diagnostic: ${nativeDiagnostic}`],
  [`無法確認副本是否已寫入；來源未刪除，請先檢查兩個路徑再重試。${where}Serial 已中斷；暫存項目未能清除：/d/.shell-projection-transfer-1`, `${notInstalled}${located}The serial connection is closed.\nTemporary items could not be removed: /d/.shell-projection-transfer-1`],
  [`副本已寫入，但無法確認最終權限；來源未刪除。${where}命令失敗 (1)`, `${notFinal}${located}The command failed (exit status 1).`],
  [`副本已寫入，但無法確認最終權限；來源未刪除。${where}CONFLICT: 複製成功，但複本權限未完全套用；保留來源`, `${notFinal}${located}CONFLICT: Copying succeeded, but the copy did not get all of its permissions. The source was kept.`],
  [`無法確認此目的項目與其他目的項目是不同項目；來源未刪除，請先檢查兩個路徑再重試。${where}${identityFailure}`, `${notSeparate}${located}${identityEnglish}`],
];
for (const [raw, english] of unfinished) {
  assert.equal(translate(raw), english);
  assert.equal(translate(english), english, 'unfinished-cut error is idempotent');
  const rest = english.split(transferDestination).join('').split(transferSource).join('').split(nativeDiagnostic).join('');
  assert.ok(!/[\u3400-\u9fff]/u.test(rest), `only the paths may stay in Chinese: ${english}`);
}
locale = 'zh-TW';
for (const [raw] of unfinished) assert.equal(translate(raw), raw, 'Traditional Chinese stays byte-for-byte unchanged');
assert.equal(translate(identityFailure), identityFailure);
// No DOM, successful response traversal, Error mutation, or translation service is required.
console.log('Error i18n passed: locale switching, stable codes, anchored templates, preserved paths/details, idempotence, and native diagnostic fallback');
