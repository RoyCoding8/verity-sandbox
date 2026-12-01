// Run with node desktop/ui/src/verify/providerModels.test.mjs, then open the printed URL.
if (typeof document === "undefined") {
  const viteModule = "vite", urlModule = "node:url";
  const { createServer } = await import(/* @vite-ignore */ viteModule);
  const { fileURLToPath } = await import(/* @vite-ignore */ urlModule);
  const server = await createServer({
    root: fileURLToPath(new URL("../..", import.meta.url)),
    server: { port: 5198, strictPort: true },
    plugins: [{ name: "provider-test-page", configureServer(server) {
      server.middlewares.use("/__provider_result", (req, res) => {
        let result = "";
        req.on("data", (chunk) => { result += chunk; });
        req.on("end", () => { console.log(result); process.exitCode = result.startsWith("PASS ") ? 0 : 1; res.end("received"); void server.close(); });
      });
      server.middlewares.use("/__provider_test", async (_req, res) => {
        res.setHeader("Content-Type", "text/html");
        res.end(await server.transformIndexHtml("/__provider_test", '<div id="root"></div><pre id="result">Running</pre><script>addEventListener("error",e=>document.getElementById("result").textContent=e.message);addEventListener("unhandledrejection",e=>document.getElementById("result").textContent=String(e.reason))</script><script type="module" src="/src/verify/providerModels.test.mjs"></script>'));
      });
    } }],
  });
  await server.listen();
  console.log("Provider behavior checks: http://localhost:5198/__provider_test");
} else {
  const { createElement, useState } = await import("react");
  const { createRoot } = await import("react-dom/client");
  const { flushSync } = await import("react-dom");
  const { ProviderSettingsModal } = await import("../components/ProviderSettingsModal.tsx");
  const { tauriApi } = await import("../api/tauri.ts");
  const { usePiWorkspace } = await import("../state/piStore.ts");
  const checks = [];
  function assert(ok, message) { if (!ok) throw new Error(message); checks.push(message); }
  const tick = () => new Promise((resolve) => setTimeout(resolve, 20));
  const bodyHas = (text) => document.body.textContent.includes(text);
  const statusHas = (text) => document.querySelector('[role="status"]').textContent.includes(text);
  const alertHas = (text) => document.querySelector('[role="alert"]')?.textContent.includes(text);
  const root = createRoot(document.getElementById("root"));
  let setOpen, actions, rerender;
  const provider = { id: "local", name: "Local", api: "openai-completions", base_url: "http://127.0.0.1:8000/v1", models: ["manual"], sign_in_url: null, has_api_key: true };
  tauriApi.listenPiEvents = async () => () => {};
  function App() {
    const [open, changeOpen] = useState(true);
    const [, setRevision] = useState(0);
    rerender = () => setRevision((revision) => revision + 1);
    setOpen = changeOpen;
    actions = usePiWorkspace().actions;
    return createElement(ProviderSettingsModal, { open, providers: [provider], onClose: () => changeOpen(false), onSave: actions.upsertProvider, onDelete: actions.deleteProvider });
  }
  const button = (label) => [...document.querySelectorAll("button")].find((el) => el.textContent.trim() === label);
  const clickEl = async (el) => { flushSync(() => el.click()); await tick(); };
  async function click(label) { const el = button(label); if (!el || el.disabled) throw new Error(`Unavailable button: ${label}`); await clickEl(el); }
  const input = (label) => [...document.querySelectorAll("label")].find((el) => el.textContent.includes(label))?.querySelector("input");
  async function type(el, value) {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set.call(el, value);
    flushSync(() => el.dispatchEvent(new Event("input", { bubbles: true })));
    await tick();
  }
  async function selectProtocol(name) {
    await clickEl(document.querySelector('[aria-label="API Protocol"]'));
    await clickEl([...document.querySelectorAll('[role="option"]')].find((el) => el.textContent.includes(name)));
  }
  function deferred() { let resolve, reject; const promise = new Promise((yes, no) => { resolve = yes; reject = no; }); return { promise, resolve, reject }; }
  let pending, requests = [];
  let mutations = 0, bootstraps = 0;
  const bootstrap = tauriApi.bootstrapPiWorkspace;
  tauriApi.bootstrapPiWorkspace = async () => { bootstraps += 1; return bootstrap(); };
  tauriApi.upsertProvider = async () => { mutations += 1; throw new Error("disk write failed"); };
  tauriApi.deleteProvider = async () => { mutations += 1; throw new Error("delete failed"); };
  const previewScan = tauriApi.scanProviderModels;
  tauriApi.scanProviderModels = (draft) => { requests.push(draft); pending = deferred(); return pending.promise; };
  const startScan = async () => { await click("Scan for models"); return pending; };
  const resolveScan = async (req, models) => { req.resolve(models); await tick(); };
  const rejectScan = async (req, message) => { req.reject(new Error(message)); await tick(); };
  async function scanAndInvalidate(mutate, staleToken, isError = false) {
    const req = await startScan();
    await mutate();
    await (isError ? rejectScan(req, staleToken) : resolveScan(req, [staleToken]));
  }
  try {
    flushSync(() => root.render(createElement(App)));
    await tick();
    const initialBootstraps = bootstraps;
    await click("Edit");
    const first = await startScan();
    assert(requests[0].provider_id === "local" && requests[0].api_key === undefined, "Saved-key scan uses the draft provider ID and omitted key");
    flushSync(rerender); await tick();
    await resolveScan(first, ["discovered", "discovered", " ", "manual"]);
    assert(statusHas("Found 2"), "Candidates are normalized and deduplicated");
    assert(button("Add selected model"), "Parent rerender does not cancel an otherwise valid request");
    assert(bodyHas("Models (1)"), "Scan leaves manual models unchanged until selection");
    await click("Add selected model");
    assert(bodyHas("Models (2)") && button("Add selected model").disabled, "Explicit selection adds once and preserves manual model");
    await click("Add model"); await type(document.querySelector('[aria-label="New model ID"]'), "discovered"); await click("Save model");
    assert(bodyHas("Models (2)"), "Manual entry cannot duplicate a discovered model");
    await rejectScan(await startScan(), "retryable scan failure");
    assert(statusHas("retryable"), "Scan failure is visible and retry remains available");
    await scanAndInvalidate(() => type(input("Base URL"), "http://127.0.0.1:9000/prefix/v1"), "stale-model");
    assert(!bodyHas("stale-model") && button("Scan for models"), "Endpoint edits invalidate an in-flight result");
    await scanAndInvalidate(() => type(input("Display Name"), "New name"), "old request failure", true);
    assert(!bodyHas("old request failure"), "Input edits reject stale errors as well as stale catalogs");
    for (const [label, value] of [["Display Name", "Changed"], ["API Key", "draft-key"]]) {
      await scanAndInvalidate(() => type(input(label), value), "stale-input-model");
      assert(!bodyHas("stale-input-model"), `${label} edits invalidate an in-flight result`);
    }
    await scanAndInvalidate(() => selectProtocol("openai-responses"), "old-protocol-model");
    assert(!bodyHas("old-protocol-model"), "Protocol edits invalidate an in-flight result");
    await scanAndInvalidate(() => click("Reset form"), "old-reset-model");
    assert(!bodyHas("old-reset-model") && input("Provider ID").value === "", "Reset invalidates an in-flight result");
    await type(input("Base URL"), "http://localhost:8000");
    await scanAndInvalidate(() => type(input("Provider ID"), "new-draft"), "old-id-model");
    assert(requests.at(-1).provider_id === undefined && !bodyHas("old-id-model"), "Unsaved provider scanning works and ID edits reject stale results");
    await scanAndInvalidate(async () => { await click("Close"); flushSync(() => setOpen(true)); await tick(); }, "closed-model");
    assert(!bodyHas("closed-model"), "Closing and reopening rejects a prior result");
    assert(mutations === 0 && bootstraps === initialBootstraps, "Scanning never saves providers or restarts the workspace");
    await click("Edit"); await click("Update provider");
    assert(alertHas("disk write failed") && input("Provider ID").value === "local" && bodyHas("Models (1)"), "Store save failure reaches the modal and preserves the draft");
    await click("Delete"); await click("Confirm delete");
    assert(alertHas("delete failed") && input("Provider ID").value === "local", "Store delete failure preserves edit state and confirmation");
    await type(input("API Key"), "temporary-key");
    const keyed = await startScan();
    assert(requests.at(-1).api_key === "temporary-key", "Entered key overrides only the scan request");
    await resolveScan(keyed, []);
    assert(statusHas("No models found"), "Empty catalog is visible and permits manual entry");
    await scanAndInvalidate(() => clickEl(document.querySelector('input[type="checkbox"]')), "old-clear-model");
    assert(!bodyHas("old-clear-model"), "Clear-key changes invalidate an in-flight result");
    const cleared = await startScan();
    assert(requests.at(-1).api_key === "", "Clear key explicitly suppresses stored credentials during scan");
    await resolveScan(cleared, []);
    await previewScan({ api: "openai-completions", base_url: "http://localhost:8000" }).then(() => { throw new Error("Preview fabricated a catalog"); }, (error) => assert(error.message.includes("desktop app"), "Browser preview clearly rejects real-network scanning"));
    await selectProtocol("google-generative-ai");
    assert(button("Scan for models").disabled && statusHas("Google Generative AI") && bodyHas("Models (1)"), "Google profiles retain manual models and clearly disable unsupported scanning");
    document.getElementById("result").textContent = `PASS ${checks.length} checks\n${checks.join("\n")}`;
  } catch (error) {
    document.getElementById("result").textContent = `FAIL after ${checks.length} checks: ${error.stack}`;
  }
  await fetch("/__provider_result", { method: "POST", body: document.getElementById("result").textContent });
}
