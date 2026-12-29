// Runs before the page. The page is an app, so it is not loaded again, printed, saved or
// replaced by a file. Everything else stays: copy, paste, select all, undo, find and zoom.
addEventListener("keydown", (e) => {
  // Numbers of the keys as the browser sees them, which are the same on every keyboard layout.
  const F5 = 116, REFRESH = 168, WITH_CTRL = [79 /* O */, 80 /* P */, 82 /* R */, 83 /* S */, 85 /* U */];
  // AltGr counts as Ctrl and Alt. It writes letters such as the Polish ones on O and S.
  const ctrl = e.ctrlKey && !e.altKey && !e.getModifierState("AltGraph");
  if (e.keyCode === F5 || e.keyCode === REFRESH || (ctrl && WITH_CTRL.includes(e.keyCode))) e.preventDefault();
}, true);
