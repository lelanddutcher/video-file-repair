// The only hand-written JavaScript in the app. It reports errors that happen before the Rust
// (WebAssembly) code runs, such as a blocked or failed .wasm load, so a scripted run sees them
// on stdout (dev_report prints only when FOOTAGEFIX_DEV_AUTORUN is set). Once the Rust code
// runs, its panic hook takes over (shell/src/lib.rs).
(function () {
  function report(m) {
    try { window.__TAURI__.core.invoke('dev_report', { line: JSON.stringify({ bootError: String(m) }) }); } catch (e) {}
  }
  window.addEventListener('error', function (e) { report(e.message + ' @' + e.filename + ':' + e.lineno); });
  window.addEventListener('unhandledrejection', function (e) { report(e.reason && e.reason.stack || e.reason); });
  document.addEventListener('securitypolicyviolation', function (e) { report('CSP ' + e.violatedDirective + ' ' + e.blockedURI); });
})();
