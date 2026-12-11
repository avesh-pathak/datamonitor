// Data Monitor landing page interactions (vanilla JS, no framework).
(() => {
  "use strict";
  const root = document.documentElement;

  // Theme: stored choice wins; default is light (matches the Next.js
  // ThemeProvider defaultTheme="light", storageKey="dm-theme").
  const stored = localStorage.getItem("dm-theme");
  if (stored === "dark" || stored === "light") root.classList.toggle("dark", stored === "dark");
  const paintToggle = () => {
    document.querySelectorAll("[data-theme-toggle]").forEach((b) => {
      const dark = root.classList.contains("dark");
      b.textContent = dark ? "☀" : "☾";
      b.title = dark ? "Switch to light mode" : "Switch to dark mode";
      b.setAttribute("aria-label", b.title);
    });
  };
  paintToggle();
  document.querySelectorAll("[data-theme-toggle]").forEach((b) =>
    b.addEventListener("click", () => {
      const dark = !root.classList.contains("dark");
      root.classList.toggle("dark", dark);
      localStorage.setItem("dm-theme", dark ? "dark" : "light");
      paintToggle();
    })
  );

  // Header state on scroll.
  const header = document.querySelector(".site-header");
  const onScroll = () => header && header.classList.toggle("scrolled", window.scrollY > 14);
  onScroll();
  window.addEventListener("scroll", onScroll, { passive: true });

  // Mobile sheet.
  const sheet = document.getElementById("mobileSheet");
  const backdrop = document.getElementById("sheetBackdrop");
  const setSheet = (open) => { sheet.classList.toggle("open", open); backdrop.classList.toggle("open", open); };
  document.querySelectorAll("[data-open-menu]").forEach((b) => b.addEventListener("click", () => setSheet(true)));
  document.querySelectorAll("[data-close-menu]").forEach((b) => b.addEventListener("click", () => setSheet(false)));
  backdrop.addEventListener("click", () => setSheet(false));

  // Generic tab groups: [data-tabs] container with [data-tab] buttons and
  // [data-panel] sections matched by data-panel="name".
  document.querySelectorAll("[data-tabs]").forEach((group) => {
    const buttons = group.querySelectorAll("[data-tab]");
    const panels = group.querySelectorAll("[data-panel]");
    buttons.forEach((btn) =>
      btn.addEventListener("click", () => {
        const name = btn.dataset.tab;
        buttons.forEach((b) => b.setAttribute("aria-selected", String(b === btn)));
        panels.forEach((p) => { p.hidden = p.dataset.panel !== name; });
      })
    );
  });

  // Copy install commands.
  const copyBtn = document.getElementById("copyCmd");
  if (copyBtn) {
    copyBtn.addEventListener("click", async () => {
      const label = copyBtn.querySelector("[data-copy-label]");
      try {
        await navigator.clipboard.writeText(copyBtn.dataset.copyText);
        if (label) label.textContent = "Copied";
        setTimeout(() => { if (label) label.textContent = "Copy"; }, 1800);
      } catch { /* clipboard unavailable */ }
    });
  }

  // Reveal on scroll (progressive: content is visible without JS).
  const io = new IntersectionObserver((entries) => {
    for (const e of entries) if (e.isIntersecting) { e.target.dataset.visible = "true"; io.unobserve(e.target); }
  }, { threshold: 0.12 });
  document.querySelectorAll(".reveal").forEach((el) => io.observe(el));
})();
