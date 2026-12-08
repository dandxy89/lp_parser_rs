(function () {
  "use strict";
  // 1. Colour-scheme toggle: two-state UI over the tri-state meta ("light dark", "light", "dark")
  var metaScheme = document.querySelector('meta[name="color-scheme"]');
  var themeBtn = document.querySelector(".theme-toggle");
  var osDark = window.matchMedia("(prefers-color-scheme: dark)");
  function storedScheme() {
    try {
      var v = localStorage.getItem("color-scheme") || localStorage.getItem("theme");
      return v === "light" || v === "dark" ? v : null;
    } catch (e) { return null; }
  }
  function effectiveDark() {
    var s = storedScheme();
    return s ? s === "dark" : osDark.matches;
  }
  function applyScheme(value) {
    if (metaScheme) metaScheme.content = value || "light dark";
    if (themeBtn) {
      var d = effectiveDark();
      themeBtn.textContent = d ? "light" : "dark";
      themeBtn.setAttribute("aria-label", d ? "Switch to light theme" : "Switch to dark theme");
    }
  }
  if (themeBtn && metaScheme) {
    themeBtn.addEventListener("click", function () {
      var target = effectiveDark() ? "light" : "dark";
      var matchesSystem = (target === "dark") === osDark.matches;
      try {
        localStorage.removeItem("theme");
        if (matchesSystem) localStorage.removeItem("color-scheme");
        else localStorage.setItem("color-scheme", target);
      } catch (e) { /* storage blocked: the choice lasts for this page only */ }
      applyScheme(matchesSystem ? "light dark" : target);
    });
    osDark.addEventListener("change", function () { applyScheme(storedScheme()); });
    window.addEventListener("storage", function (e) {
      if (e.key === "color-scheme" || e.key === null) applyScheme(storedScheme());
    });
    applyScheme(storedScheme());
  }
  // 2. Single-row header: inline links when they fit, popover menu when they do not
  var header = document.querySelector(".site-header");
  var inner = header && header.querySelector(".header-inner");
  var menu = document.getElementById("site-menu");
  var supportsPopover = Object.hasOwn(HTMLElement.prototype, "popover");
  var lastHeaderWidth = 0;
  function syncNavbar() {
    if (!header || !inner || !menu) return;
    var wasOpen = supportsPopover && menu.matches(":popover-open");
    header.classList.add("is-measuring", "is-wide");
    menu.removeAttribute("popover");
    var fits = inner.scrollWidth <= inner.clientWidth;
    header.classList.toggle("is-wide", fits);
    if (!fits) {
      menu.setAttribute("popover", "auto");
      if (wasOpen) menu.showPopover();
    }
    requestAnimationFrame(function () { header.classList.remove("is-measuring"); });
  }
  if (header && inner && menu && "ResizeObserver" in window) {
    var ro = new ResizeObserver(function () {
      var w = header.clientWidth;
      if (header.classList.contains("is-wide") || w > lastHeaderWidth) syncNavbar();
      lastHeaderWidth = w;
    });
    ro.observe(header);
    ro.observe(menu);
    syncNavbar();
  } else if (menu) {
    menu.setAttribute("popover", "auto");
  }
  // Without native popover, make the menu buttons toggle [hidden]-style visibility
  if (!supportsPopover) {
    document.querySelectorAll("[popovertarget]").forEach(function (btn) {
      btn.addEventListener("click", function () {
        var t = document.getElementById(btn.getAttribute("popovertarget"));
        if (t) t.classList.toggle(":popover-open");
      });
    });
  }
  // The docs tree is a popover below 56rem and a plain sidebar above it
  var docsSidebar = document.getElementById("docs-sidebar");
  var manualMq = window.matchMedia("(min-width: 56rem)");
  function syncDocsSidebar() {
    if (!docsSidebar) return;
    if (manualMq.matches) docsSidebar.removeAttribute("popover");
    else docsSidebar.setAttribute("popover", "auto");
  }
  if (docsSidebar) {
    manualMq.addEventListener("change", syncDocsSidebar);
    syncDocsSidebar();
  }
  // 3. Quickstart tabs (hidden="until-found" panels follow Find-in-Page matches)
  document.querySelectorAll("[data-tabs]").forEach(function (root) {
    var tabs = Array.from(root.querySelectorAll('[role="tab"]'));
    var panels = Array.from(root.querySelectorAll('[role="tabpanel"]'));
    function activate(selectedTab, moveFocus) {
      tabs.forEach(function (tab, idx) {
        var active = tab === selectedTab;
        tab.setAttribute("aria-selected", active ? "true" : "false");
        tab.tabIndex = active ? 0 : -1;
        var panel = panels[idx];
        if (!panel) return;
        if (active) {
          panel.removeAttribute("hidden");
          panel.tabIndex = 0;
        } else {
          panel.setAttribute("hidden", "until-found");
          panel.removeAttribute("tabindex");
        }
      });
      selectedTab.scrollIntoView({ block: "nearest", inline: "nearest" });
      if (moveFocus) selectedTab.focus();
    }
    tabs.forEach(function (tab, idx) {
      tab.addEventListener("click", function () { activate(tab, false); });
      tab.addEventListener("keydown", function (e) {
        var next = null;
        if (e.key === "ArrowRight") next = tabs[(idx + 1) % tabs.length];
        else if (e.key === "ArrowLeft") next = tabs[(idx - 1 + tabs.length) % tabs.length];
        else if (e.key === "Home") next = tabs[0];
        else if (e.key === "End") next = tabs[tabs.length - 1];
        if (next) { e.preventDefault(); activate(next, true); }
      });
      if (panels[idx]) {
        panels[idx].addEventListener("beforematch", function () { activate(tab, false); });
      }
    });
  });
  // 4. "On this page" scrollspy: native :target-current where supported, else IntersectionObserver
  var tocLinks = Array.from(document.querySelectorAll(".toc-list a[href^='#']"));
  if (tocLinks.length) {
    if (window.CSS && CSS.supports("scroll-target-group: auto")) {
      var syncAria = function () {
        var cur = document.querySelector(".toc-list a:target-current");
        tocLinks.forEach(function (a) {
          if (a === cur) a.setAttribute("aria-current", "true");
          else a.removeAttribute("aria-current");
        });
      };
      syncAria();
      document.addEventListener("scrollend", syncAria);
    } else if ("IntersectionObserver" in window) {
      var targets = tocLinks
        .map(function (a) { return document.getElementById(a.getAttribute("href").slice(1)); })
        .filter(Boolean);
      var spy = new IntersectionObserver(function (entries) {
        entries.forEach(function (entry) {
          if (!entry.isIntersecting) return;
          var hash = "#" + entry.target.id;
          tocLinks.forEach(function (a) {
            var on = a.getAttribute("href") === hash;
            a.classList.toggle("target-current", on);
            if (on) a.setAttribute("aria-current", "true");
            else a.removeAttribute("aria-current");
          });
        });
      }, { rootMargin: "-20% 0px -65% 0px", threshold: 0 });
      targets.forEach(function (t) { spy.observe(t); });
    }
  }
  // 5. Copy buttons on <pre> blocks and the install table's commands
  if (navigator.clipboard) {
    document.querySelectorAll("pre, #install td code").forEach(function (el) {
      var inPre = el.tagName === "PRE";
      var btn = document.createElement("button");
      btn.type = "button";
      btn.className = "copy" + (inPre ? "" : " inline");
      btn.textContent = "copy";
      btn.setAttribute("aria-label", "Copy code to clipboard");
      btn.addEventListener("click", function () {
        navigator.clipboard.writeText(el.innerText.trim()).then(
          function () { btn.textContent = "copied"; },
          function () { btn.textContent = "failed"; }
        ).then(function () {
          setTimeout(function () { btn.textContent = "copy"; }, 1400);
        });
      });
      if (inPre) {
        var w = document.createElement("div");
        w.className = "pre-wrap";
        el.replaceWith(w);
        w.append(el, btn);
      } else {
        el.after(btn);
      }
    });
  }
  // 6. Demo video: play once scrolled into view, and only without reduced-motion
  var videos = document.querySelectorAll("video.demo");
  if (videos.length && window.matchMedia("(prefers-reduced-motion: no-preference)").matches) {
    videos.forEach(function (video) {
      // a rejected play() (autoplay policy) leaves the poster and controls up
      var play = function () { video.play().catch(function () { /* poster stays */ }); };
      if (!("IntersectionObserver" in window)) { play(); return; }
      var io = new IntersectionObserver(function (entries) {
        if (entries[0].isIntersecting) { play(); io.disconnect(); }
      });
      io.observe(video);
    });
  }
})();
