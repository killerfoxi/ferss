/* ferss — Core UI interactivity (Milestone 3).
 * Keyboard navigation & scroll-to-mark-read layer onto window.Ferss in Milestone 4.
 */
(() => {
  "use strict";

  const THEME_KEY = "ferss-theme";
  const SIDEBAR_KEY = "ferss-sidebar-collapsed";
  const UNREAD_ONLY_KEY = "ferss-sidebar-unread-only";
  const MOBILE_QUERY = window.matchMedia("(max-width: 800px)");

  const qs = (sel, root = document) => root.querySelector(sel);
  const qsa = (sel, root = document) => Array.from(root.querySelectorAll(sel));

  async function api(url, options = {}) {
    const headers = Object.assign(
      { Accept: "application/json" },
      options.body ? { "Content-Type": "application/json" } : {},
      options.headers || {}
    );
    const resp = await fetch(url, {
      ...options,
      headers,
      body: options.body ? JSON.stringify(options.body) : undefined,
    });
    const text = await resp.text();
    let data = null;
    if (text) {
      try {
        data = JSON.parse(text);
      } catch (_) {
        data = null;
      }
    }
    if (!resp.ok) {
      const msg = (data && data.error) || `Request failed (${resp.status})`;
      throw new Error(msg);
    }
    return data;
  }

  function toast(message, { type = "info", actionLabel = null, onAction = null, duration = 4000 } = {}) {
    const container = qs("#toast-container");
    if (!container) return null;
    const el = document.createElement("div");
    el.className = `toast toast-${type}`;
    const span = document.createElement("span");
    span.textContent = message;
    el.appendChild(span);

    if (actionLabel && typeof onAction === "function") {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "toast-action";
      btn.textContent = actionLabel;
      btn.addEventListener("click", () => {
        onAction();
        el.remove();
      });
      el.appendChild(btn);
    }

    container.appendChild(el);
    if (duration > 0) {
      window.setTimeout(() => el.remove(), duration);
    }
    return el;
  }

  function setBadgeCount(el, count) {
    if (!el) return;
    el.textContent = String(count);
    el.classList.toggle("is-zero", count === 0);
  }

  function applyCounts(counts) {
    if (!counts) return;
    setBadgeCount(qs("#sidebar-total-unread"), counts.total_unread);

    const overviewUnread = qs("#overview-total-unread");
    if (overviewUnread) overviewUnread.textContent = String(counts.total_unread);

    const overviewNew = qs("#overview-total-new");
    if (overviewNew) {
      overviewNew.textContent = "";
      if (counts.total_new > 0) {
        const dot = document.createElement("span");
        dot.className = "new-dot";
        dot.setAttribute("aria-hidden", "true");
        overviewNew.appendChild(dot);
        overviewNew.appendChild(document.createTextNode(` ${counts.total_new}`));
      } else {
        overviewNew.textContent = "0";
      }
    }

    const totalNewBadge = qs("#sidebar-total-new");
    if (totalNewBadge) {
      if (counts.total_new > 0) {
        totalNewBadge.textContent = `+${counts.total_new}`;
        totalNewBadge.hidden = false;
      } else {
        totalNewBadge.hidden = true;
      }
    }

    for (const folderOv of counts.folders || []) {
      const fid = folderOv.folder.id;
      setBadgeCount(qs(`[data-folder-unread-id="${CSS.escape(fid)}"]`), folderOv.unread_count);
      const details = qs(`.sidebar-folder[data-folder-id="${CSS.escape(fid)}"]`);
      if (details) details.dataset.unreadCount = String(folderOv.unread_count);
      for (const feedOv of folderOv.feeds || []) {
        updateFeedBadge(feedOv);
      }
    }
    for (const feedOv of counts.uncategorized || []) {
      updateFeedBadge(feedOv);
    }
  }

  function updateFeedBadge(feedOv) {
    const id = feedOv.feed.id;
    setBadgeCount(qs(`[data-feed-unread-id="${CSS.escape(id)}"]`), feedOv.unread_count);
    const li = qs(`.sidebar-feed[data-feed-id="${CSS.escape(id)}"]`);
    if (li) li.dataset.unreadCount = String(feedOv.unread_count);
  }

  function toggleTheme() {
    const root = document.documentElement;
    const next = root.dataset.theme === "dark" ? "light" : "dark";
    root.dataset.theme = next;
    try {
      localStorage.setItem(THEME_KEY, next);
    } catch (_) {}
  }

  function applySidebarInitialState() {
    const shell = qs(".app-shell");
    const btn = qs("#btn-toggle-sidebar");
    if (!shell) return;
    if (!MOBILE_QUERY.matches) {
      try {
        const collapsed = localStorage.getItem(SIDEBAR_KEY) === "1";
        shell.classList.toggle("sidebar-collapsed", collapsed);
        if (btn) btn.setAttribute("aria-expanded", String(!collapsed));
      } catch (_) {}
    }

    const sidebar = qs("#sidebar");
    const unreadBtn = qs("#btn-sidebar-unread-only");
    if (sidebar && unreadBtn) {
      try {
        const active = localStorage.getItem(UNREAD_ONLY_KEY) === "1";
        sidebar.classList.toggle("is-unread-only", active);
        unreadBtn.setAttribute("aria-pressed", String(active));
      } catch (_) {}
    }
  }

  function toggleSidebar() {
    const shell = qs(".app-shell");
    const btn = qs("#btn-toggle-sidebar");
    const backdrop = qs("#sidebar-backdrop");
    if (!shell) return;
    if (MOBILE_QUERY.matches) {
      const open = shell.classList.toggle("sidebar-open-mobile");
      if (backdrop) backdrop.hidden = !open;
      if (btn) btn.setAttribute("aria-expanded", String(open));
      return;
    }
    const collapsed = shell.classList.toggle("sidebar-collapsed");
    if (btn) btn.setAttribute("aria-expanded", String(!collapsed));
    try {
      localStorage.setItem(SIDEBAR_KEY, collapsed ? "1" : "0");
    } catch (_) {}
  }

  function closeMobileSidebar() {
    const shell = qs(".app-shell");
    const backdrop = qs("#sidebar-backdrop");
    const btn = qs("#btn-toggle-sidebar");
    if (!shell) return;
    shell.classList.remove("sidebar-open-mobile");
    if (backdrop) backdrop.hidden = true;
    if (btn) btn.setAttribute("aria-expanded", "false");
  }

  function toggleUnreadOnlySidebar() {
    const sidebar = qs("#sidebar");
    const btn = qs("#btn-sidebar-unread-only");
    if (!sidebar || !btn) return;
    const active = sidebar.classList.toggle("is-unread-only");
    btn.setAttribute("aria-pressed", String(active));
    try {
      localStorage.setItem(UNREAD_ONLY_KEY, active ? "1" : "0");
    } catch (_) {}
  }

  /* Modals */
  function openModal(id) {
    closeModals();
    const modal = qs(`#${id}`);
    if (!modal) return;
    modal.hidden = false;
    const focusTarget = qs("input, select, button", modal);
    if (focusTarget) focusTarget.focus();
  }

  function closeModals() {
    for (const modal of qsa(".modal")) {
      modal.hidden = true;
    }
  }

  function openSubscribeModal() {
    const step1 = qs("#subscribe-step-discover");
    const step2 = qs("#subscribe-step-confirm");
    const err1 = qs("#subscribe-error");
    const err2 = qs("#subscribe-confirm-error");
    if (step1) step1.hidden = false;
    if (step2) step2.hidden = true;
    if (err1) err1.hidden = true;
    if (err2) err2.hidden = true;
    openModal("subscribe-modal");
    const urlInput = qs("#subscribe-url-input");
    if (urlInput) {
      urlInput.focus();
      urlInput.select();
    }
  }

  function renderCandidates(candidates) {
    const list = qs("#subscribe-candidates");
    const titleInput = qs("#subscribe-custom-title");
    if (!list) return;
    list.textContent = "";

    const single = candidates.length === 1;
    if (titleInput) {
      titleInput.value = "";
      titleInput.placeholder = single
        ? candidates[0].title
        : "Optional (applies only to single feed)";
    }

    for (const cand of candidates) {
      const label = document.createElement("label");
      label.className = "candidate-item";

      const checkbox = document.createElement("input");
      checkbox.type = "checkbox";
      checkbox.name = "candidate_url";
      checkbox.value = cand.url;
      checkbox.checked = single;

      const info = document.createElement("div");
      info.className = "candidate-info";

      const titleRow = document.createElement("div");
      titleRow.className = "candidate-title-row";
      const titleSpan = document.createElement("span");
      titleSpan.textContent = cand.title;
      const fmtBadge = document.createElement("span");
      fmtBadge.className = "candidate-format";
      fmtBadge.textContent = cand.format;
      titleRow.append(titleSpan, fmtBadge);

      const urlDiv = document.createElement("div");
      urlDiv.className = "candidate-url";
      urlDiv.textContent = cand.url;

      info.append(titleRow, urlDiv);
      label.append(checkbox, info);
      list.appendChild(label);
    }
  }

  function showFormError(el, message) {
    if (!el) return;
    el.textContent = message;
    el.hidden = false;
  }

  function hideFormError(el) {
    if (!el) return;
    el.hidden = true;
    el.textContent = "";
  }

  function initSubscribeFlow() {
    const discoverForm = qs("#discover-form");
    const confirmForm = qs("#subscribe-confirm-form");
    const backBtn = qs("#btn-subscribe-back");
    const step1 = qs("#subscribe-step-discover");
    const step2 = qs("#subscribe-step-confirm");
    const err1 = qs("#subscribe-error");
    const err2 = qs("#subscribe-confirm-error");

    if (backBtn) {
      backBtn.addEventListener("click", () => {
        if (step2) step2.hidden = true;
        if (step1) step1.hidden = false;
        hideFormError(err2);
      });
    }

    if (discoverForm) {
      discoverForm.addEventListener("submit", async (event) => {
        event.preventDefault();
        hideFormError(err1);
        const url = qs("#subscribe-url-input")?.value.trim();
        if (!url) return;
        const btn = qs("#btn-discover");
        if (btn) {
          btn.disabled = true;
          btn.textContent = "Discovering…";
        }
        try {
          const res = await api("/api/discover", { method: "POST", body: { url } });
          if (!res.candidates || res.candidates.length === 0) {
            showFormError(err1, "No RSS, Atom, or JSON feeds found at that URL.");
            return;
          }
          renderCandidates(res.candidates);
          if (step1) step1.hidden = true;
          if (step2) step2.hidden = false;
        } catch (err) {
          showFormError(err1, err.message);
        } finally {
          if (btn) {
            btn.disabled = false;
            btn.textContent = "Discover";
          }
        }
      });
    }

    if (confirmForm) {
      confirmForm.addEventListener("submit", async (event) => {
        event.preventDefault();
        hideFormError(err2);
        const selected = qsa('input[name="candidate_url"]:checked', confirmForm);
        if (selected.length === 0) {
          showFormError(err2, "Select at least one feed to subscribe.");
          return;
        }

        const customTitleRaw = qs("#subscribe-custom-title")?.value.trim() || null;
        const folderId = qs("#subscribe-folder")?.value || null;
        const fetchFullText = Boolean(qs("#subscribe-full-text")?.checked);
        const btn = qs("#btn-confirm-subscribe");
        if (btn) {
          btn.disabled = true;
          btn.textContent = "Subscribing…";
        }

        try {
          let lastRedirect = "/";
          for (const input of selected) {
            const payload = {
              url: input.value,
              custom_title: selected.length === 1 ? customTitleRaw : null,
              folder_id: folderId,
              fetch_full_text: fetchFullText,
            };
            const res = await api("/api/feeds", { method: "POST", body: payload });
            lastRedirect = res.redirect_url || lastRedirect;
          }
          window.location.assign(selected.length === 1 ? lastRedirect : folderId ? `/stream/folder/${folderId}` : "/");
        } catch (err) {
          showFormError(err2, err.message);
        } finally {
          if (btn) {
            btn.disabled = false;
            btn.textContent = "Subscribe";
          }
        }
      });
    }
  }

  /* Folder & Feed Management */
  function initFolderAndFeedControls() {
    const newFolderBtn = qs("#btn-new-folder");
    const newFolderForm = qs("#new-folder-form");
    if (newFolderBtn && newFolderForm) {
      newFolderBtn.addEventListener("click", () => {
        const willShow = newFolderForm.hidden;
        newFolderForm.hidden = !willShow;
        newFolderBtn.setAttribute("aria-expanded", String(willShow));
        if (willShow) qs("#new-folder-name")?.focus();
      });
      newFolderForm.addEventListener("submit", async (event) => {
        event.preventDefault();
        const name = qs("#new-folder-name")?.value.trim();
        if (!name) return;
        try {
          await api("/api/folders", { method: "POST", body: { name } });
          window.location.reload();
        } catch (err) {
          toast(err.message, { type: "error" });
        }
      });
    }

    const folderRenameForm = qs("#folder-rename-form");
    if (folderRenameForm) {
      folderRenameForm.addEventListener("submit", async (event) => {
        event.preventDefault();
        const id = folderRenameForm.dataset.folderId;
        const name = qs("#folder-rename-input")?.value.trim();
        if (!id || !name) return;
        try {
          await api(`/api/folders/${encodeURIComponent(id)}`, {
            method: "PATCH",
            body: { name },
          });
          window.location.reload();
        } catch (err) {
          toast(err.message, { type: "error" });
        }
      });
    }

    const deleteFolderBtn = qs("#btn-delete-folder");
    if (deleteFolderBtn) {
      deleteFolderBtn.addEventListener("click", async () => {
        const id = deleteFolderBtn.dataset.folderId;
        if (!id || !window.confirm("Delete this folder? Feeds inside will move to Uncategorized.")) return;
        try {
          await api(`/api/folders/${encodeURIComponent(id)}`, { method: "DELETE" });
          window.location.assign("/");
        } catch (err) {
          toast(err.message, { type: "error" });
        }
      });
    }

    const feedSettingsForm = qs("#feed-settings-form");
    if (feedSettingsForm) {
      feedSettingsForm.addEventListener("submit", async (event) => {
        event.preventDefault();
        const id = feedSettingsForm.dataset.feedId;
        const customTitle = qs("#feed-custom-title")?.value.trim() || null;
        const folderId = qs("#feed-folder-select")?.value || null;
        const fetchFullText = Boolean(qs("#feed-full-text")?.checked);
        try {
          await api(`/api/feeds/${encodeURIComponent(id)}`, {
            method: "PATCH",
            body: {
              custom_title: customTitle,
              folder_id: folderId,
              fetch_full_text: fetchFullText,
            },
          });
          window.location.reload();
        } catch (err) {
          toast(err.message, { type: "error" });
        }
      });
    }

    const unsubBtn = qs("#btn-unsubscribe-feed");
    if (unsubBtn) {
      unsubBtn.addEventListener("click", async () => {
        const id = unsubBtn.dataset.feedId;
        if (!id || !window.confirm("Unsubscribe from this feed?")) return;
        try {
          await api(`/api/feeds/${encodeURIComponent(id)}`, { method: "DELETE" });
          window.location.assign("/");
        } catch (err) {
          toast(err.message, { type: "error" });
        }
      });
    }

    const feedRefreshBtn = qs("#btn-feed-refresh");
    if (feedRefreshBtn) {
      feedRefreshBtn.addEventListener("click", () => refreshFeed(feedRefreshBtn.dataset.feedId, feedRefreshBtn));
    }
  }

  async function refreshFeed(feedId, triggerBtn) {
    if (triggerBtn) triggerBtn.disabled = true;
    try {
      const res = await api(`/api/feeds/${encodeURIComponent(feedId)}/refresh`, { method: "POST" });
      applyCounts(res.counts);
      const outcome = res.outcome;
      if (outcome.status === "failed") {
        toast(`Refresh failed: ${outcome.error || "unknown error"}`, { type: "error" });
      } else {
        const added = outcome.entries_added || 0;
        toast(added > 0 ? `Added ${added} new ${added === 1 ? "entry" : "entries"}` : "Feed is up to date");
        if (added > 0) window.location.reload();
      }
    } catch (err) {
      toast(err.message, { type: "error" });
    } finally {
      if (triggerBtn) triggerBtn.disabled = false;
    }
  }

  async function refreshAll(triggerBtn) {
    if (triggerBtn) triggerBtn.disabled = true;
    try {
      const res = await api("/api/refresh", { method: "POST" });
      applyCounts(res.counts);
      const added = (res.outcomes || []).reduce((sum, o) => sum + (o.entries_added || 0), 0);
      const failed = (res.outcomes || []).filter((o) => o.status === "failed").length;
      const suffix = failed > 0 ? ` (${failed} failed)` : "";
      toast(added > 0 ? `Fetched ${added} new entries${suffix}` : `All feeds up to date${suffix}`);
      window.location.reload();
    } catch (err) {
      toast(err.message, { type: "error" });
    } finally {
      if (triggerBtn) triggerBtn.disabled = false;
    }
  }

  async function refreshCurrent(triggerBtn) {
    const feedId = qs("#btn-refresh")?.dataset.feedId;
    if (feedId) {
      await refreshFeed(feedId, triggerBtn);
    } else {
      await refreshAll(triggerBtn);
    }
  }

  /* Entry Read / Full-Text / Mark All Read / Pagination */
  function updateEntryReadDom(article, isRead) {
    article.dataset.read = String(isRead);
    article.classList.toggle("is-read", isRead);
    article.classList.toggle("is-unread", !isRead);
    if (isRead) {
      article.dataset.new = "false";
      article.classList.remove("is-new");
      for (const dot of qsa(".new-dot", article)) dot.remove();
    }
    const readBtn = qs('[data-action="toggle-read"]', article);
    if (readBtn) readBtn.textContent = isRead ? "Keep unread" : "Mark read";
  }

  async function toggleEntryRead(article, forceRead = null) {
    const entryId = article?.dataset.entryId;
    if (!entryId) return;
    const currentlyRead = article.dataset.read === "true";
    const targetRead = forceRead === null ? !currentlyRead : forceRead;
    if (targetRead === currentlyRead) return;
    updateEntryReadDom(article, targetRead);
    try {
      const res = await api("/api/entries/read", {
        method: "POST",
        body: { entry_ids: [entryId], is_read: targetRead },
      });
      applyCounts(res.counts);
    } catch (err) {
      updateEntryReadDom(article, currentlyRead);
      toast(err.message, { type: "error" });
    }
  }

  async function fetchEntryFullText(article, triggerBtn = null) {
    const entryId = article?.dataset.entryId;
    if (!entryId) return;
    const btn = triggerBtn || qs('[data-action="full-text"]', article);
    const bodyEl = qs(".entry-body", article);
    if (btn) {
      btn.disabled = true;
      btn.textContent = "Extracting…";
    }
    try {
      const res = await api(`/api/entries/${encodeURIComponent(entryId)}/full-text`, {
        method: "POST",
      });
      if (bodyEl && res.full_text_html) {
        // XSS-SAFETY: API returns `ammonia`-sanitized `SanitizedHtml` from `ferss-core`.
        bodyEl.innerHTML = res.full_text_html;
      }
      article.dataset.hasFullText = "true";
      if (btn) btn.textContent = "Full text loaded";
      toast("Full article extracted");
    } catch (err) {
      if (btn) btn.textContent = "Full text";
      toast(`Full-text failed: ${err.message}`, { type: "error" });
    } finally {
      if (btn) btn.disabled = false;
    }
  }

  function currentScopeSpec() {
    const container = qs("#stream-container");
    if (!container) return "all";
    const scope = container.dataset.scope || "all";
    const scopeId = container.dataset.scopeId || "";
    if ((scope === "folder" || scope === "feed") && scopeId) {
      return `${scope}:${scopeId}`;
    }
    return "all";
  }

  async function markAllRead() {
    const container = qs("#stream-container");
    if (!container) return;
    const scope = currentScopeSpec();
    const fetchedAtLte = Number(container.dataset.snapshotAt || Date.now());
    try {
      const res = await api("/api/stream/mark-all-read", {
        method: "POST",
        body: { scope, fetched_at_lte: fetchedAtLte },
      });
      applyCounts(res.counts);
      const affected = res.affected_entry_ids || [];
      for (const id of affected) {
        const article = qs(`.entry[data-entry-id="${CSS.escape(id)}"]`);
        if (article) updateEntryReadDom(article, true);
      }
      if (affected.length === 0) {
        toast("Nothing to mark read");
      } else {
        toast(`Marked ${affected.length} ${affected.length === 1 ? "entry" : "entries"} read`, {
          actionLabel: "Undo",
          duration: 6000,
          onAction: async () => {
            try {
              const undoRes = await api("/api/entries/read", {
                method: "POST",
                body: { entry_ids: affected, is_read: false },
              });
              applyCounts(undoRes.counts);
              for (const id of affected) {
                const article = qs(`.entry[data-entry-id="${CSS.escape(id)}"]`);
                if (article) updateEntryReadDom(article, false);
              }
              toast("Restored unread state");
            } catch (err) {
              toast(err.message, { type: "error" });
            }
          },
        });
      }
    } catch (err) {
      toast(err.message, { type: "error" });
    }
  }

  async function loadMoreEntries(btn) {
    const container = qs("#stream-container");
    const list = qs("#entries-list");
    if (!container || !list || !btn) return;
    const offset = btn.dataset.nextOffset || "0";
    const params = new URLSearchParams({
      scope: currentScopeSpec(),
      view: container.dataset.view || "expanded",
      filter: container.dataset.filter || "unread",
      sort: container.dataset.sort || "newest",
      offset,
    });
    btn.disabled = true;
    btn.textContent = "Loading…";
    try {
      const res = await api(`/api/stream/entries?${params.toString()}`);
      if (res.html) {
        // XSS-SAFETY: Fragment is server-rendered by Maud with `SanitizedHtml` witness types.
        list.insertAdjacentHTML("beforeend", res.html);
      }
      if (res.has_more) {
        btn.dataset.nextOffset = String(res.next_offset);
        btn.disabled = false;
        btn.textContent = "Load more entries";
      } else {
        btn.closest(".load-more-wrap")?.remove();
      }
    } catch (err) {
      btn.disabled = false;
      btn.textContent = "Load more entries";
      toast(err.message, { type: "error" });
    }
  }

  function initDelegatedInteractions() {
    document.addEventListener("click", (event) => {
      const openSub = event.target.closest("[data-open-subscribe]");
      if (openSub) {
        event.preventDefault();
        openSubscribeModal();
        return;
      }

      const closeModal = event.target.closest("[data-close-modal]");
      if (closeModal) {
        closeModals();
        return;
      }

      const actionBtn = event.target.closest("[data-action]");
      if (actionBtn) {
        const article = actionBtn.closest(".entry");
        if (actionBtn.dataset.action === "toggle-read") {
          event.preventDefault();
          toggleEntryRead(article);
          return;
        }
        if (actionBtn.dataset.action === "full-text") {
          event.preventDefault();
          fetchEntryFullText(article, actionBtn);
          return;
        }
      }

      const row = event.target.closest(".entry-row[data-toggle-expand]");
      if (row) {
        const article = row.closest(".entry");
        const expandable = qs(".entry-expandable", article);
        if (!article || !expandable) return;
        const willExpand = article.dataset.expanded !== "true";
        article.dataset.expanded = String(willExpand);
        article.classList.toggle("is-expanded", willExpand);
        article.classList.toggle("is-collapsed", !willExpand);
        expandable.hidden = !willExpand;
        for (const el of qsa(".entry.is-active")) el.classList.remove("is-active");
        article.classList.add("is-active");
        if (willExpand && article.dataset.read !== "true") {
          toggleEntryRead(article, true);
        }
      }
    });

    document.addEventListener("keydown", (event) => {
      if (event.key === "Escape") {
        closeModals();
        const active = document.activeElement;
        if (active && active.id === "search-input") {
          active.blur();
        }
      }
    });
  }

  function initButtons() {
    qs("#btn-theme-toggle")?.addEventListener("click", toggleTheme);
    qs("#btn-toggle-sidebar")?.addEventListener("click", toggleSidebar);
    qs("#sidebar-backdrop")?.addEventListener("click", closeMobileSidebar);
    qs("#btn-sidebar-unread-only")?.addEventListener("click", toggleUnreadOnlySidebar);
    qs("#btn-help")?.addEventListener("click", () => openModal("help-modal"));
    qs("#btn-refresh")?.addEventListener("click", (e) => refreshCurrent(e.currentTarget));
    qs("#btn-refresh-all")?.addEventListener("click", (e) => refreshAll(e.currentTarget));
    qs("#btn-mark-all-read")?.addEventListener("click", markAllRead);
    qs("#btn-load-more")?.addEventListener("click", (e) => loadMoreEntries(e.currentTarget));

    qs("#btn-clear-new")?.addEventListener("click", async () => {
      try {
        const res = await api("/api/session/clear-new", { method: "POST" });
        applyCounts(res.counts);
        for (const dot of qsa(".new-dot")) dot.remove();
        toast("Cleared new markers");
      } catch (err) {
        toast(err.message, { type: "error" });
      }
    });
  }

  window.Ferss = {
    api,
    toast,
    applyCounts,
    toggleTheme,
    toggleSidebar,
    openModal,
    closeModals,
    openSubscribeModal,
    refreshCurrent,
    refreshAll,
    markAllRead,
    toggleEntryRead,
    updateEntryReadDom,
    fetchEntryFullText,
    loadMoreEntries,
  };

  applySidebarInitialState();
  initButtons();
  initSubscribeFlow();
  initFolderAndFeedControls();
  initDelegatedInteractions();
})();
