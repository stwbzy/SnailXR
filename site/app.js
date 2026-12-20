/* SnailXR Website — Progressive Enhancement Script
 * Theme persistence, mobile navigation, segmented tabs, clipboard copy,
 * and client-side compatibility matrix filtering.
 */
(function () {
  "use strict";

  var STORAGE_KEY = "snailxr-theme";
  var root = document.documentElement;

  /* ── Theme Toggle ──────────────────────────────────────────────────────── */

  function currentTheme() {
    return root.getAttribute("data-theme") === "dark" ? "dark" : "light";
  }

  function applyTheme(theme, persist) {
    root.setAttribute("data-theme", theme);
    if (persist) {
      try {
        localStorage.setItem(STORAGE_KEY, theme);
      } catch (_) {}
    }
    var btn = document.querySelector("[data-theme-toggle]");
    if (btn) {
      var next = theme === "dark" ? "light" : "dark";
      btn.setAttribute("aria-label", "Switch to " + next + " theme");
      btn.setAttribute("aria-pressed", String(theme === "dark"));
      var label = btn.querySelector("[data-theme-label]");
      if (label) {
        label.textContent = theme === "dark" ? "Light" : "Dark";
      }
      var sun = btn.querySelector("[data-icon-sun]");
      var moon = btn.querySelector("[data-icon-moon]");
      if (sun && moon) {
        sun.style.display = theme === "dark" ? "block" : "none";
        moon.style.display = theme === "dark" ? "none" : "block";
      }
    }
  }

  var themeBtn = document.querySelector("[data-theme-toggle]");
  if (themeBtn) {
    applyTheme(currentTheme(), false);
    themeBtn.addEventListener("click", function () {
      applyTheme(currentTheme() === "dark" ? "light" : "dark", true);
    });
  }

  /* ── Mobile Navigation ─────────────────────────────────────────────────── */

  var menuBtn = document.querySelector("[data-menu-toggle]");
  var nav = document.querySelector("[data-site-nav]");
  if (menuBtn && nav) {
    menuBtn.addEventListener("click", function () {
      var open = nav.classList.toggle("open");
      menuBtn.setAttribute("aria-expanded", String(open));
    });
    document.addEventListener("keydown", function (e) {
      if (e.key === "Escape" && nav.classList.contains("open")) {
        nav.classList.remove("open");
        menuBtn.setAttribute("aria-expanded", "false");
        menuBtn.focus();
      }
    });
  }

  /* ── Toast Feedback ────────────────────────────────────────────────────── */

  var toastEl = null;
  var toastTimer = null;

  function showToast(message) {
    if (!toastEl) {
      toastEl = document.createElement("div");
      toastEl.className = "toast";
      toastEl.setAttribute("role", "status");
      toastEl.setAttribute("aria-live", "polite");
      document.body.appendChild(toastEl);
    }
    toastEl.textContent = message;
    toastEl.classList.add("visible");
    clearTimeout(toastTimer);
    toastTimer = setTimeout(function () {
      toastEl.classList.remove("visible");
    }, 2000);
  }

  /* ── Segmented Tabs (Install / Distro / Firewall) ──────────────────────── */

  document.querySelectorAll("[data-tabs]").forEach(function (group) {
    var tabs = Array.prototype.slice.call(group.querySelectorAll('[role="tab"]'));
    var panels = Array.prototype.slice.call(group.querySelectorAll('[role="tabpanel"]'));

    function activate(index, moveFocus) {
      tabs.forEach(function (tab, i) {
        var active = i === index;
        tab.setAttribute("aria-selected", String(active));
        tab.tabIndex = active ? 0 : -1;
        var targetId = tab.getAttribute("aria-controls");
        var panel = panels.find(function (p) { return p.id === targetId; });
        if (panel) {
          panel.hidden = !active;
        }
      });
      if (moveFocus && tabs[index]) {
        tabs[index].focus();
      }
    }

    tabs.forEach(function (tab, i) {
      tab.addEventListener("click", function () {
        activate(i, false);
      });
      tab.addEventListener("keydown", function (e) {
        if (e.key === "ArrowRight") {
          e.preventDefault();
          activate((i + 1) % tabs.length, true);
        } else if (e.key === "ArrowLeft") {
          e.preventDefault();
          activate((i - 1 + tabs.length) % tabs.length, true);
        } else if (e.key === "Home") {
          e.preventDefault();
          activate(0, true);
        } else if (e.key === "End") {
          e.preventDefault();
          activate(tabs.length - 1, true);
        }
      });
    });
  });

  /* ── Copy Command Buttons ──────────────────────────────────────────────── */

  document.querySelectorAll("[data-copy-target]").forEach(function (btn) {
    btn.addEventListener("click", function () {
      var id = btn.getAttribute("data-copy-target");
      var target = document.getElementById(id);
      if (!target) return;
      var text = target.textContent.trim();

      function done() {
        var label = btn.querySelector("[data-copy-label]");
        if (label) {
          var prev = label.textContent;
          label.textContent = "Copied";
          setTimeout(function () { label.textContent = prev; }, 1600);
        }
        showToast("Command copied to clipboard");
      }

      if (navigator.clipboard && navigator.clipboard.writeText) {
        navigator.clipboard.writeText(text).then(done).catch(function () {
          fallbackCopy(text, done);
        });
      } else {
        fallbackCopy(text, done);
      }
    });
  });

  function fallbackCopy(text, cb) {
    var area = document.createElement("textarea");
    area.value = text;
    area.setAttribute("readonly", "");
    area.style.position = "fixed";
    area.style.opacity = "0";
    document.body.appendChild(area);
    area.select();
    try {
      document.execCommand("copy");
      cb();
    } catch (_) {
      showToast("Select and copy manually");
    }
    document.body.removeChild(area);
  }

  /* ── Compatibility Matrix Filtering ────────────────────────────────────── */

  var compatRoot = document.querySelector("[data-compat-matrix]");
  if (compatRoot) {
    var rows = Array.prototype.slice.call(compatRoot.querySelectorAll("[data-compat-row]"));
    var catBtns = Array.prototype.slice.call(compatRoot.querySelectorAll("[data-filter-category]"));
    var statusBtns = Array.prototype.slice.call(compatRoot.querySelectorAll("[data-filter-status]"));
    var searchInput = compatRoot.querySelector("[data-compat-search]");
    var clearBtn = compatRoot.querySelector("[data-search-clear]");
    var kbdHint = compatRoot.querySelector("[data-search-kbd]");
    var countEl = compatRoot.querySelector("[data-compat-count]");
    var emptyEl = compatRoot.querySelector("[data-compat-empty]");
    var resetBtn = compatRoot.querySelector("[data-compat-reset]");

    var state = {
      category: "all",
      status: "all",
      query: ""
    };

    function updateMatrix() {
      var q = state.query.trim().toLowerCase();
      var shown = 0;

      rows.forEach(function (row) {
        var cat = row.getAttribute("data-category");
        var status = row.getAttribute("data-status");
        var text = row.textContent.toLowerCase();

        var matchCat = state.category === "all" || cat === state.category;
        var matchStatus = state.status === "all" || status === state.status;
        var matchQuery = !q || text.indexOf(q) !== -1;

        var visible = matchCat && matchStatus && matchQuery;
        row.hidden = !visible;
        if (visible) shown += 1;
      });

      if (countEl) {
        countEl.textContent = "Showing " + shown + " of " + rows.length + " components";
      }
      if (emptyEl) {
        emptyEl.hidden = shown > 0;
      }
      if (clearBtn && kbdHint) {
        var hasText = q.length > 0;
        clearBtn.classList.toggle("visible", hasText);
        kbdHint.style.display = hasText ? "none" : "inline-flex";
      }
    }

    catBtns.forEach(function (btn) {
      btn.addEventListener("click", function () {
        state.category = btn.getAttribute("data-filter-category");
        catBtns.forEach(function (b) {
          b.setAttribute("aria-pressed", String(b === btn));
        });
        updateMatrix();
      });
    });

    statusBtns.forEach(function (btn) {
      btn.addEventListener("click", function () {
        state.status = btn.getAttribute("data-filter-status");
        statusBtns.forEach(function (b) {
          b.setAttribute("aria-pressed", String(b === btn));
        });
        updateMatrix();
      });
    });

    if (searchInput) {
      searchInput.addEventListener("input", function () {
        state.query = searchInput.value;
        updateMatrix();
      });
      document.addEventListener("keydown", function (e) {
        if (e.key === "/" && document.activeElement !== searchInput && !e.metaKey && !e.ctrlKey) {
          var tag = document.activeElement ? document.activeElement.tagName : "";
          if (tag !== "INPUT" && tag !== "TEXTAREA") {
            e.preventDefault();
            searchInput.focus();
          }
        }
      });
    }

    if (clearBtn && searchInput) {
      clearBtn.addEventListener("click", function () {
        searchInput.value = "";
        state.query = "";
        updateMatrix();
        searchInput.focus();
      });
    }

    if (resetBtn) {
      resetBtn.addEventListener("click", function () {
        state.category = "all";
        state.status = "all";
        state.query = "";
        if (searchInput) searchInput.value = "";
        catBtns.forEach(function (b) {
          b.setAttribute("aria-pressed", String(b.getAttribute("data-filter-category") === "all"));
        });
        statusBtns.forEach(function (b) {
          b.setAttribute("aria-pressed", String(b.getAttribute("data-filter-status") === "all"));
        });
        updateMatrix();
      });
    }

    updateMatrix();
  }
})();
