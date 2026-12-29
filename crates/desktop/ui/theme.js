// Runs before the first paint, so a dark window never flashes white. state.js takes over after that.
try {
  const theme = localStorage.getItem("lf.theme");
  if (theme === "light" || theme === "dark") document.documentElement.dataset.theme = theme;
} catch { /* only a comfort */ }
