//! WebView2 がフォーカスを持つとキー入力が winit に届かないため、ページのキャプチャ相 keydown で
//! ブラウザショートカットを検知して IPC (`{key, ctrl, alt, shift, meta}`) で通知する。
//! 判定条件は `floating_browser_shortcut` と一致させること（一致したキーだけページ・WebView2 既定動作を止める）。

pub const SHORTCUT_SCRIPT: &str = r#"(() => {
  const ipc = window.ipc;
  if (!ipc) return;
  const post = ipc.postMessage.bind(ipc);
  window.addEventListener('keydown', (e) => {
    const k = e.key.length === 1 ? e.key.toLowerCase() : e.key;
    const c = e.ctrlKey, a = e.altKey, s = e.shiftKey, m = e.metaKey;
    const cmdOrCtrl = c !== m && !a;
    const onlyCmd = m && !c && !a;
    const onlyAlt = a && !c && !m;
    const hit = (k === 'Escape' && !c && !a && !m)
      || (k === '/' && (onlyCmd || onlyAlt))
      || (cmdOrCtrl && !s && (k === 'l' || k === 't' || k === 'w' || k === 'r'))
      || (k === 'Tab' && c && !m && !a)
      || (onlyCmd && !s && (k === '[' || k === ']'))
      || (onlyAlt && !s && (k === 'ArrowLeft' || k === 'ArrowRight'));
    if (!hit) return;
    e.preventDefault();
    e.stopImmediatePropagation();
    post(JSON.stringify({ key: e.key, ctrl: c, alt: a, shift: s, meta: m }));
  }, true);
})();"#;
