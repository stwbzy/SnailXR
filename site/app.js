/* SnailXR website: tabs, copy buttons and the compatibility filters. */
(function () {
  "use strict";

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

  /* ── Copy buttons ──────────────────────────────────────────────────────── */

  document.querySelectorAll("[data-copy-target]").forEach(function (btn) {
    var label = btn.querySelector("[data-copy-label]");
    var timer = null;
    // Named so that a screen reader hears the result.
    label.setAttribute("aria-live", "polite");

    function say(text) {
      label.textContent = text;
      clearTimeout(timer);
      timer = setTimeout(function () { label.textContent = "Copy"; }, 1800);
    }

    btn.addEventListener("click", function () {
      var code = document.getElementById(btn.getAttribute("data-copy-target"));
      function select() {
        // No clipboard access: leave the text selected, ready for Ctrl+C.
        getSelection().selectAllChildren(code);
        say("Ctrl+C");
      }
      if (!navigator.clipboard) return select();
      navigator.clipboard.writeText(code.textContent.trim()).then(function () {
        say("Copied");
      }, select);
    });
  });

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
