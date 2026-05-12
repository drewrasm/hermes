import { useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import "./App.css";

function App() {
  const [backupPath, setBackupPath] = useState("");
  const [password, setPassword] = useState("");
  const [status, setStatus] = useState("");
  const [isLoading, setIsLoading] = useState(false);

  async function logMessages() {
    setIsLoading(true);
    setStatus("Reading messages...");

    // #region agent log
    fetch('http://127.0.0.1:7734/ingest/11606d27-f91f-42e8-a090-fee46b7f000f', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', 'X-Debug-Session-Id': '5085b2' },
      body: JSON.stringify({
        sessionId: '5085b2',
        runId: 'initial',
        hypothesisId: 'H3',
        location: 'src/App.tsx:logMessages-start',
        message: 'invoke(log_backup_messages) about to fire',
        data: { pathLen: backupPath.length, hasPassword: password.length > 0 },
        timestamp: Date.now(),
      }),
    }).catch(() => {});
    // #endregion

    const t0 = Date.now();
    try {
      const count = await invoke<number>("log_backup_messages", {
        path: backupPath,
        password: password.length > 0 ? password : null,
        limit: 5,
      });
      // #region agent log
      fetch('http://127.0.0.1:7734/ingest/11606d27-f91f-42e8-a090-fee46b7f000f', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json', 'X-Debug-Session-Id': '5085b2' },
        body: JSON.stringify({
          sessionId: '5085b2',
          runId: 'initial',
          hypothesisId: 'H5',
          location: 'src/App.tsx:logMessages-resolved',
          message: 'invoke resolved',
          data: { count, elapsedMs: Date.now() - t0 },
          timestamp: Date.now(),
        }),
      }).catch(() => {});
      // #endregion
      setStatus(`Logged ${count} messages. Check the Tauri terminal output.`);
    } catch (error) {
      // #region agent log
      fetch('http://127.0.0.1:7734/ingest/11606d27-f91f-42e8-a090-fee46b7f000f', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json', 'X-Debug-Session-Id': '5085b2' },
        body: JSON.stringify({
          sessionId: '5085b2',
          runId: 'initial',
          hypothesisId: 'H5',
          location: 'src/App.tsx:logMessages-rejected',
          message: 'invoke rejected',
          data: { error: String(error), elapsedMs: Date.now() - t0 },
          timestamp: Date.now(),
        }),
      }).catch(() => {});
      // #endregion
      setStatus(String(error));
    } finally {
      setIsLoading(false);
    }
  }

  return (
    <main className="container">
      <h1>Hermes</h1>
      <p>Paste an iOS backup folder or a direct messages database path.</p>

      <form
        className="column"
        onSubmit={(e) => {
          e.preventDefault();
          logMessages();
        }}
      >
        <input
          id="backup-path-input"
          value={backupPath}
          onChange={(e) => setBackupPath(e.currentTarget.value)}
          placeholder="~/Library/Application Support/MobileSync/Backup/<deviceid>"
        />
        <input
          id="backup-password-input"
          type="password"
          value={password}
          onChange={(e) => setPassword(e.currentTarget.value)}
          placeholder="Backup password (leave blank if not encrypted)"
        />
        <button type="submit" disabled={isLoading}>
          {isLoading ? "Reading..." : "Log 5 messages"}
        </button>
      </form>
      <p>{status}</p>
    </main>
  );
}

export default App;
