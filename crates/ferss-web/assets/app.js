/* ferss — Interactive UI + Google Reader Vim Keyboard & Scroll Engine (Milestone 4).
 * Zero external deps, optimistic <16ms DOM updates, debounced batched read sync.
 */
(() => {
  "use strict";

  const THEME_KEY = "ferss-theme";
  const SIDEBAR_KEY = "ferss-sidebar-collapsed";
  const UNREAD_ONLY_KEY = "ferss-sidebar-unread-only";
  const REFRESH_PENDING_KEY = "ferss-refresh-pending";
  const REFRESH_POLL_MS = 1500;
  const MOBILE_QUERY = window.matchMedia("(max-width: 800px)");

  const READING_LINE_PX = 80;
  const SCROLL_TOP_MARGIN_PX = 12;
  const SCROLL_STEP_RATIO = 0.85;
  const BOTTOM_EPSILON_PX = 24;
  const TOP_EPSILON_PX = 24;
  const READ_BATCH_DEBOUNCE_MS = 250;
  const CHORD_TIMEOUT_MS = 1000;
  const SUPPRESS_SCROLL_MS = 250;
  const LOAD_MORE_LOOKAHEAD = 5;
  const FOLDER_AUTO_OPEN_MS = 350;

  const qs = (sel, root = document) => root.querySelector(sel);
  const qsa = (sel, root = document) => Array.from(root.querySelectorAll(sel));
  const closestEl = (target, sel) => {
    const el = target instanceof Element ? target : target?.parentElement;
    return el ? el.closest(sel) : null;
  };
  const CSRF_TOKEN = qs('meta[name="csrf-token"]')?.getAttribute("content") || "";

  /* Ephemeral per-entry state for Full Text toggle & in-flight deduplication */
  const entryBodyCache = new WeakMap();
  const fullTextInFlight = new WeakSet();
  const autoFullTextAttempted = new WeakSet();
  const scopesMarkingRead = new Set();

  /* Batched scroll-to-mark-read state */
  const pendingReadIds = new Set();
  const pendingReadMeta = new Map();
  let readFlushTimer = 0;
  let suppressScrollReadUntil = 0;
  let scrollRafId = 0;

  /* Chord state (`g h`, `g a`) */
  let pendingChord = null;
  let chordTimer = 0;

  /* One-shot guard preventing a focus-moving shortcut's char/keypress event from leaking into the input */
  let suppressedShortcutKey = null;
  let suppressedShortcutTimer = 0;

  /* Pagination state */
  let isLoadingMore = false;
  let loadMoreObserver = null;

  async function api(url, options = {}) {
    const headers = Object.assign(
      { Accept: "application/json" },
      CSRF_TOKEN ? { "X-CSRF-Token": CSRF_TOKEN } : {},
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
    const safe = Math.max(0, Number(count) || 0);
    el.textContent = String(safe);
    el.classList.toggle("is-zero", safe === 0);
  }

  function parseBadgeCount(el) {
    if (!el) return 0;
    const parsed = Number.parseInt(el.textContent || "0", 10);
    return Number.isFinite(parsed) ? parsed : 0;
  }

  function setStreamHeaderCount(count) {
    const headerCount = qs(".stream-header .header-count");
    if (!headerCount) return;
    headerCount.textContent = `${Math.max(0, count)} unread`;
  }

  function applyCounts(counts) {
    if (!counts) return;
    setBadgeCount(qs("#sidebar-total-unread"), counts.total_unread);
    setBadgeCount(qs("#sidebar-total-filtered"), counts.total_filtered);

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

    const streamContainer = qs("#stream-container");
    const activeScope = streamContainer?.dataset.scope || "";
    const activeScopeId = streamContainer?.dataset.scopeId || "";
    if (activeScope === "all") {
      setStreamHeaderCount(counts.total_unread);
    } else if (activeScope === "filtered") {
      const headerCount = qs(".stream-header .header-count");
      if (headerCount) {
        headerCount.textContent = `${Math.max(0, Number(counts.total_filtered) || 0)} muted`;
      }
    }

    for (const folderOv of counts.folders || []) {
      const fid = folderOv.folder.id;
      setBadgeCount(qs(`[data-folder-unread-id="${CSS.escape(fid)}"]`), folderOv.unread_count);
      const details = qs(`.sidebar-folder[data-folder-id="${CSS.escape(fid)}"]`);
      if (details) details.dataset.unreadCount = String(folderOv.unread_count);
      if (activeScope === "folder" && activeScopeId === fid) {
        setStreamHeaderCount(folderOv.unread_count);
      }
      for (const feedOv of folderOv.feeds || []) {
        updateFeedBadge(feedOv, activeScope, activeScopeId);
      }
    }
    for (const feedOv of counts.uncategorized || []) {
      updateFeedBadge(feedOv, activeScope, activeScopeId);
    }
  }

  function updateOverviewFeedNew(feedId, newCount) {
    const cell = qs(`[data-overview-feed-new="${CSS.escape(feedId)}"]`);
    if (!cell) return;
    const safe = Math.max(0, Number(newCount) || 0);
    cell.textContent = "";
    if (safe > 0) {
      const pill = document.createElement("span");
      pill.className = "new-pill";
      const dot = document.createElement("span");
      dot.className = "new-dot";
      dot.setAttribute("aria-hidden", "true");
      pill.append(dot, document.createTextNode(String(safe)));
      cell.appendChild(pill);
    } else {
      const muted = document.createElement("span");
      muted.className = "muted";
      muted.textContent = "0";
      cell.appendChild(muted);
    }
  }

  function updateFeedBadge(feedOv, activeScope, activeScopeId) {
    const id = feedOv.feed.id;
    const escapedId = CSS.escape(id);
    const unread = Math.max(0, Number(feedOv.unread_count) || 0);
    setBadgeCount(qs(`[data-feed-unread-id="${escapedId}"]`), unread);
    const overviewUnreadBtn = qs(`[data-overview-feed-unread="${escapedId}"]`);
    if (overviewUnreadBtn) {
      setBadgeCount(overviewUnreadBtn, unread);
      overviewUnreadBtn.disabled = unread === 0;
    }
    updateOverviewFeedNew(id, feedOv.new_count);
    const li = qs(`.sidebar-feed[data-feed-id="${escapedId}"]`);
    if (li) li.dataset.unreadCount = String(unread);
    if (activeScope === "feed" && activeScopeId === id) {
      setStreamHeaderCount(unread);
    }
  }

  function adjustUnreadCountsOptimistic(feedId, delta) {
    if (!delta) return;

    const totalBadge = qs("#sidebar-total-unread");
    if (totalBadge) {
      setBadgeCount(totalBadge, parseBadgeCount(totalBadge) + delta);
    }

    let folderId = null;
    if (feedId) {
      const escapedFeed = CSS.escape(feedId);
      const feedBadge = qs(`[data-feed-unread-id="${escapedFeed}"]`);
      const nextFeed = Math.max(0, parseBadgeCount(feedBadge) + delta);
      if (feedBadge) setBadgeCount(feedBadge, nextFeed);
      const li = qs(`.sidebar-feed[data-feed-id="${escapedFeed}"]`);
      if (li) {
        li.dataset.unreadCount = String(nextFeed);
        const folderDetails = li.closest(".sidebar-folder");
        if (folderDetails) {
          folderId = folderDetails.dataset.folderId || null;
          const folderBadge = qs(`[data-folder-unread-id="${CSS.escape(folderId || "")}"]`);
          const nextFolder = Math.max(0, parseBadgeCount(folderBadge) + delta);
          if (folderBadge) setBadgeCount(folderBadge, nextFolder);
          folderDetails.dataset.unreadCount = String(nextFolder);
        }
      }
    }

    const streamContainer = qs("#stream-container");
    const headerCount = qs(".stream-header .header-count");
    if (streamContainer && headerCount) {
      const scope = streamContainer.dataset.scope;
      const scopeId = streamContainer.dataset.scopeId;
      const matches =
        scope === "all" ||
        (scope === "feed" && scopeId === feedId) ||
        (scope === "folder" && folderId && scopeId === folderId);
      if (matches) {
        const current = Number.parseInt(headerCount.textContent || "0", 10);
        if (Number.isFinite(current)) {
          setStreamHeaderCount(current + delta);
        }
      }
    }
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

  /* Pending callbacks for reusable rename & confirm modals */
  let renameSubmitHandler = null;
  let confirmSubmitHandler = null;
  let subscribeInFlight = false;

  /* Sidebar context menu state */
  let contextMenuTrigger = null;

  /* Modals */
  function openModal(id, { focusSelector = null } = {}) {
    clearChord();
    closeContextMenu();
    closeModals();
    const modal = qs(`#${id}`);
    if (!modal) return;
    modal.hidden = false;
    const focusTarget = focusSelector
      ? qs(focusSelector, modal)
      : qs("input, select, button", modal);
    if (focusTarget) focusTarget.focus();
  }

  function closeModals() {
    for (const modal of qsa(".modal")) {
      if (subscribeInFlight && modal.id === "subscribe-modal") continue;
      modal.hidden = true;
    }
    renameSubmitHandler = null;
    confirmSubmitHandler = null;
  }

  function openRenameModal({
    title,
    label,
    value,
    required = true,
    hint = "",
    placeholder = "",
    onSubmit,
  }) {
    const titleEl = qs("#rename-modal-title");
    const labelEl = qs("#rename-label");
    const inputEl = qs("#rename-input");
    const hintEl = qs("#rename-hint");
    const errEl = qs("#rename-error");
    const submitBtn = qs("#btn-rename-submit");
    if (!inputEl) return;

    if (titleEl) titleEl.textContent = title;
    if (labelEl) labelEl.textContent = label;
    inputEl.value = value || "";
    inputEl.required = required;
    inputEl.placeholder = placeholder;
    if (hintEl) {
      hintEl.textContent = hint;
      hintEl.hidden = !hint;
    }
    hideFormError(errEl);
    if (submitBtn) {
      submitBtn.disabled = false;
      submitBtn.textContent = "Save";
    }

    openModal("rename-modal", { focusSelector: "#rename-input" });
    renameSubmitHandler = onSubmit;
    inputEl.select();
  }

  function openConfirmModal({ title, message, confirmLabel = "Confirm", onConfirm }) {
    const titleEl = qs("#confirm-modal-title");
    const msgEl = qs("#confirm-modal-message");
    const errEl = qs("#confirm-error");
    const submitBtn = qs("#btn-confirm-submit");
    if (titleEl) titleEl.textContent = title;
    if (msgEl) msgEl.textContent = message;
    hideFormError(errEl);
    if (submitBtn) {
      submitBtn.disabled = false;
      submitBtn.textContent = confirmLabel;
    }

    openModal("confirm-modal", { focusSelector: ".modal-footer [data-close-modal]" });
    confirmSubmitHandler = onConfirm;
  }

  function initReusableModals() {
    const renameForm = qs("#rename-form");
    if (renameForm) {
      let renameInFlight = false;
      renameForm.addEventListener("submit", async (event) => {
        event.preventDefault();
        const handler = renameSubmitHandler;
        if (renameInFlight || typeof handler !== "function") return;
        const inputEl = qs("#rename-input");
        const errEl = qs("#rename-error");
        const submitBtn = qs("#btn-rename-submit");
        hideFormError(errEl);
        const value = inputEl ? inputEl.value.trim() : "";
        if (inputEl?.required && !value) {
          showFormError(errEl, "Please enter a name.");
          inputEl.focus();
          return;
        }
        renameInFlight = true;
        if (submitBtn) {
          submitBtn.disabled = true;
          submitBtn.textContent = "Saving…";
        }
        try {
          await handler(value);
          closeModals();
        } catch (err) {
          showFormError(errEl, err.message);
        } finally {
          renameInFlight = false;
          if (submitBtn) {
            submitBtn.disabled = false;
            submitBtn.textContent = "Save";
          }
        }
      });
    }

    const confirmBtn = qs("#btn-confirm-submit");
    if (confirmBtn) {
      const prevDefaultLabel = confirmBtn.textContent || "Confirm";
      let confirmInFlight = false;
      confirmBtn.addEventListener("click", async () => {
        const handler = confirmSubmitHandler;
        if (confirmInFlight || confirmBtn.disabled || typeof handler !== "function") return;
        const errEl = qs("#confirm-error");
        hideFormError(errEl);
        const label = confirmBtn.textContent || prevDefaultLabel;
        confirmInFlight = true;
        confirmBtn.disabled = true;
        try {
          await handler();
          closeModals();
        } catch (err) {
          showFormError(errEl, err.message);
        } finally {
          confirmInFlight = false;
          confirmBtn.disabled = false;
          confirmBtn.textContent = label;
        }
      });
    }
  }

  function isContextMenuOpen() {
    const menu = qs("#sidebar-context-menu");
    return Boolean(menu && !menu.hidden);
  }

  function closeContextMenu({ restoreFocus = false } = {}) {
    const menu = qs("#sidebar-context-menu");
    if (!menu || menu.hidden) return false;
    menu.hidden = true;
    menu.textContent = "";
    const trigger = contextMenuTrigger;
    contextMenuTrigger = null;
    if (restoreFocus && trigger && typeof trigger.focus === "function" && trigger.isConnected) {
      trigger.focus();
    }
    return true;
  }

  function activeOpenModal() {
    return qs(".modal:not([hidden])");
  }

  function setSubscribeCloseLocked(locked) {
    subscribeInFlight = locked;
    const modal = qs("#subscribe-modal");
    if (!modal) return;
    for (const btn of qsa("button[data-close-modal]", modal)) {
      btn.disabled = locked;
    }
  }

  function openSubscribeModal() {
    if (subscribeInFlight) return;
    const step1 = qs("#subscribe-step-discover");
    const step2 = qs("#subscribe-step-confirm");
    const step3 = qs("#subscribe-step-progress");
    const discoverProgress = qs("#discover-progress");
    const err1 = qs("#subscribe-error");
    const err2 = qs("#subscribe-confirm-error");
    const err3 = qs("#subscribe-progress-error");
    const progActions = qs("#subscribe-progress-actions");
    if (step1) step1.hidden = false;
    if (step2) step2.hidden = true;
    if (step3) step3.hidden = true;
    if (discoverProgress) discoverProgress.hidden = true;
    if (err1) err1.hidden = true;
    if (err2) err2.hidden = true;
    if (err3) err3.hidden = true;
    if (progActions) progActions.hidden = true;
    openModal("subscribe-modal", { focusSelector: "#subscribe-url-input" });
    const urlInput = qs("#subscribe-url-input");
    if (urlInput) {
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

  const SUBSCRIBE_STAGE_ORDER = [
    "saving",
    "fetching",
    "parsing",
    "classifying",
    "saving_entries",
    "extracting_full_text",
  ];
  const SUBSCRIBE_POLL_MS = 250;
  const delayMs = (ms) => new Promise((resolve) => window.setTimeout(resolve, ms));

  function resetSubscribeProgressView({ fullTextOnPoll }) {
    const ring = qs("#subscribe-progress-ring");
    const percentEl = qs("#subscribe-progress-percent");
    const detailEl = qs("#subscribe-progress-detail");
    const errEl = qs("#subscribe-progress-error");
    const actionsEl = qs("#subscribe-progress-actions");
    const stepsList = qs("#subscribe-progress-steps");

    if (ring) {
      ring.style.setProperty("--progress", "0%");
      ring.setAttribute("aria-valuenow", "0");
      ring.classList.remove("is-complete", "is-failed");
    }
    if (percentEl) percentEl.textContent = "0%";
    if (detailEl) detailEl.textContent = "Preparing…";
    hideFormError(errEl);
    if (actionsEl) actionsEl.hidden = true;

    if (stepsList) {
      for (const li of qsa(".progress-step", stepsList)) {
        const isExtract = li.dataset.stage === "extracting_full_text";
        li.classList.toggle("hidden", isExtract && !fullTextOnPoll);
        li.classList.remove("is-done", "is-active", "is-failed");
        li.classList.add("is-pending");
        const icon = qs(".progress-step-icon", li);
        if (icon) icon.textContent = "○";
        const count = qs(".progress-step-count", li);
        if (count) count.textContent = "";
      }
    }
  }

  function renderSubscribeProgress(
    progress,
    { isComplete = false, isFailed = false, fallbackStage = "saving" } = {}
  ) {
    if (!progress) return;
    const rawPercent = Number(progress.percent);
    const percent = isComplete
      ? 100
      : Math.max(0, Math.min(100, Number.isFinite(rawPercent) ? Math.round(rawPercent) : 0));

    const ring = qs("#subscribe-progress-ring");
    const percentEl = qs("#subscribe-progress-percent");
    const detailEl = qs("#subscribe-progress-detail");
    const stepsList = qs("#subscribe-progress-steps");

    if (ring) {
      ring.style.setProperty("--progress", `${percent}%`);
      ring.setAttribute("aria-valuenow", String(percent));
      ring.classList.toggle("is-complete", isComplete);
      ring.classList.toggle("is-failed", isFailed);
    }
    if (percentEl) percentEl.textContent = `${percent}%`;
    if (detailEl && typeof progress.detail === "string") {
      detailEl.textContent = progress.detail;
    }

    if (!stepsList) return;
    const effectiveStage =
      progress.stage === "failed" ? fallbackStage : progress.stage;
    const activeIdx = SUBSCRIBE_STAGE_ORDER.indexOf(effectiveStage);
    const markAllDone = isComplete || progress.stage === "completed";

    for (const li of qsa(".progress-step", stepsList)) {
      const stage = li.dataset.stage || "";
      const idx = SUBSCRIBE_STAGE_ORDER.indexOf(stage);
      const icon = qs(".progress-step-icon", li);
      const count = qs(".progress-step-count", li);

      li.classList.remove("is-done", "is-active", "is-pending", "is-failed");
      if (markAllDone || (activeIdx !== -1 && idx !== -1 && idx < activeIdx)) {
        li.classList.add("is-done");
        if (icon) icon.textContent = "✓";
      } else if (idx === activeIdx) {
        li.classList.add("is-active");
        if (isFailed) {
          li.classList.add("is-failed");
          if (icon) icon.textContent = "!";
        } else if (icon) {
          icon.textContent = "●";
        }
        if (count) {
          count.textContent =
            progress.current != null && progress.total != null
              ? `(${progress.current} / ${progress.total})`
              : "";
        }
      } else {
        li.classList.add("is-pending");
        if (icon) icon.textContent = "○";
        if (count) count.textContent = "";
      }
    }
  }

  function initSubscribeFlow() {
    const discoverForm = qs("#discover-form");
    const confirmForm = qs("#subscribe-confirm-form");
    const backBtn = qs("#btn-subscribe-back");
    const progressBackBtn = qs("#btn-subscribe-progress-back");
    const discoverProgress = qs("#discover-progress");
    const step1 = qs("#subscribe-step-discover");
    const step2 = qs("#subscribe-step-confirm");
    const step3 = qs("#subscribe-step-progress");
    const feedLabelEl = qs("#subscribe-progress-feed-label");
    const err1 = qs("#subscribe-error");
    const err2 = qs("#subscribe-confirm-error");
    const err3 = qs("#subscribe-progress-error");
    const progActions = qs("#subscribe-progress-actions");

    if (backBtn) {
      backBtn.addEventListener("click", () => {
        if (step2) step2.hidden = true;
        if (step1) step1.hidden = false;
        hideFormError(err2);
      });
    }

    if (progressBackBtn) {
      progressBackBtn.addEventListener("click", () => {
        if (subscribeInFlight) return;
        if (step3) step3.hidden = true;
        if (step2) step2.hidden = false;
        hideFormError(err3);
        if (progActions) progActions.hidden = true;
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
        if (discoverProgress) discoverProgress.hidden = false;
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
          if (discoverProgress) discoverProgress.hidden = true;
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
        if (subscribeInFlight) return;
        hideFormError(err2);
        const selected = qsa('input[name="candidate_url"]:checked', confirmForm);
        if (selected.length === 0) {
          showFormError(err2, "Select at least one feed to subscribe.");
          return;
        }

        const customTitleRaw = qs("#subscribe-custom-title")?.value.trim() || null;
        const folderId = qs("#subscribe-folder")?.value || null;
        const fullTextMode = qs("#subscribe-full-text-mode")?.value || "manual";
        const fullTextOnPoll = fullTextMode === "on_poll";

        if (step2) step2.hidden = true;
        if (step3) step3.hidden = false;
        resetSubscribeProgressView({ fullTextOnPoll });
        setSubscribeCloseLocked(true);

        let lastStage = "saving";
        let lastProgress = {
          stage: "saving",
          percent: 5,
          current: null,
          total: null,
          detail: "Preparing…",
        };

        try {
          let lastRedirect = "/";
          for (let idx = 0; idx < selected.length; idx += 1) {
            const input = selected[idx];
            const item = input.closest(".candidate-item");
            const candidateTitle =
              (selected.length === 1 && customTitleRaw) ||
              qs(".candidate-title-row span", item)?.textContent?.trim() ||
              input.value;

            if (feedLabelEl) {
              feedLabelEl.textContent =
                selected.length === 1
                  ? candidateTitle
                  : `Feed ${idx + 1} of ${selected.length} — ${candidateTitle}`;
            }

            if (idx > 0) {
              lastStage = "saving";
              lastProgress = {
                stage: "saving",
                percent: 5,
                current: null,
                total: null,
                detail: "Preparing…",
              };
              resetSubscribeProgressView({ fullTextOnPoll });
            }

            const payload = {
              url: input.value,
              custom_title: selected.length === 1 ? customTitleRaw : null,
              folder_id: folderId,
              full_text_mode: fullTextMode,
            };

            let job = await api("/api/feeds/subscribe", { method: "POST", body: payload });
            const jobId = job?.job_id;
            if (!jobId) {
              throw new Error("Server did not return a subscribe job ID.");
            }

            while (job?.status?.state === "running") {
              const prog = job.status.progress;
              if (prog) {
                lastProgress = prog;
                if (SUBSCRIBE_STAGE_ORDER.includes(prog.stage)) {
                  lastStage = prog.stage;
                }
                renderSubscribeProgress(prog, { fallbackStage: lastStage });
              }
              await delayMs(SUBSCRIBE_POLL_MS);
              job = await api(`/api/feeds/subscribe/${encodeURIComponent(jobId)}`);
            }

            if (job?.status?.state === "failed") {
              if (job.status.progress) {
                lastProgress = job.status.progress;
              }
              throw new Error(job.status.error || "Failed to subscribe to feed.");
            }

            if (job?.status?.state === "completed") {
              const prog = job.status.progress || {
                stage: "completed",
                percent: 100,
                current: null,
                total: null,
                detail: "Subscribed",
              };
              lastProgress = prog;
              renderSubscribeProgress(prog, { isComplete: true });
              lastRedirect = job.redirect_url || lastRedirect;
            }
          }

          await delayMs(SUBSCRIBE_POLL_MS);
          setSubscribeCloseLocked(false);
          flushPendingReads({ keepalive: true });
          window.location.assign(
            selected.length === 1 ? lastRedirect : folderId ? `/stream/folder/${folderId}` : "/"
          );
        } catch (err) {
          const message = err?.message || "Failed to subscribe to feed.";
          setSubscribeCloseLocked(false);
          renderSubscribeProgress(
            {
              stage: "failed",
              percent: lastProgress.percent,
              current: lastProgress.current,
              total: lastProgress.total,
              detail: message,
            },
            { isFailed: true, fallbackStage: lastStage }
          );
          showFormError(err3, message);
          if (progActions) progActions.hidden = false;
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
        const fullTextMode = qs("#feed-full-text-mode")?.value || "manual";
        try {
          await api(`/api/feeds/${encodeURIComponent(id)}`, {
            method: "PATCH",
            body: {
              custom_title: customTitle,
              folder_id: folderId,
              full_text_mode: fullTextMode,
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
    const prevText = triggerBtn?.textContent;
    if (triggerBtn) {
      triggerBtn.disabled = true;
      if (triggerBtn.id === "btn-refresh") triggerBtn.textContent = "Refreshing…";
    }
    try {
      const res = await api(`/api/feeds/${encodeURIComponent(feedId)}/refresh`, { method: "POST" });
      applyCounts(res.counts);
      const outcome = res.outcome;
      if (outcome.status === "failed") {
        toast(`Refresh failed: ${outcome.error || "unknown error"}`, { type: "error" });
      } else {
        const added = outcome.entries_added || 0;
        toast(added > 0 ? `Added ${added} new ${added === 1 ? "entry" : "entries"}` : "Feed is up to date");
        if (added > 0) {
          await flushPendingReads();
          window.location.reload();
        }
      }
    } catch (err) {
      toast(err.message, { type: "error" });
    } finally {
      if (triggerBtn) {
        triggerBtn.disabled = false;
        if (prevText !== undefined) triggerBtn.textContent = prevText;
      }
    }
  }

  let refreshPollTimer = 0;

  function setRefreshButtonsBusy(busy) {
    for (const id of ["btn-refresh", "btn-refresh-all"]) {
      const btn = qs(`#${id}`);
      if (!btn) continue;
      if (busy) {
        if (!btn.dataset.idleLabel) {
          btn.dataset.idleLabel = btn.textContent || "↻ Refresh";
        }
        btn.disabled = true;
        btn.textContent = "Refreshing…";
      } else {
        btn.disabled = false;
        if (btn.dataset.idleLabel) {
          btn.textContent = btn.dataset.idleLabel;
          delete btn.dataset.idleLabel;
        }
      }
    }
  }

  function clearRefreshPending() {
    if (refreshPollTimer) {
      window.clearTimeout(refreshPollTimer);
      refreshPollTimer = 0;
    }
    try {
      sessionStorage.removeItem(REFRESH_PENDING_KEY);
    } catch (_) {}
    setRefreshButtonsBusy(false);
  }

  function scheduleRefreshPoll() {
    if (refreshPollTimer) return;
    refreshPollTimer = window.setTimeout(pollRefreshStatus, REFRESH_POLL_MS);
  }

  async function pollRefreshStatus() {
    refreshPollTimer = 0;
    try {
      const res = await api("/api/refresh/status");
      if (res?.counts) applyCounts(res.counts);
      const status = res?.status || {};
      if (status.state === "running") {
        setRefreshButtonsBusy(true);
        scheduleRefreshPoll();
        return;
      }
      clearRefreshPending();
      if (status.state === "completed") {
        const added = Number(status.entries_added) || 0;
        const failed = Number(status.failed) || 0;
        const suffix = failed > 0 ? ` (${failed} failed)` : "";
        if (added > 0) {
          toast(
            `Fetched ${added} new ${added === 1 ? "entry" : "entries"}${suffix}`,
            {
              actionLabel: "Reload",
              duration: 8000,
              onAction: () => {
                flushPendingReads({ keepalive: true });
                window.location.reload();
              },
            }
          );
        } else {
          toast(`All feeds up to date${suffix}`);
        }
      } else if (status.state === "failed") {
        toast(`Refresh failed: ${status.error || "unknown error"}`, { type: "error" });
      }
    } catch (err) {
      clearRefreshPending();
      toast(err.message, { type: "error" });
    }
  }

  function initRefreshStatusPolling() {
    let pending = false;
    try {
      pending = sessionStorage.getItem(REFRESH_PENDING_KEY) === "1";
    } catch (_) {}
    if (pending) {
      setRefreshButtonsBusy(true);
      pollRefreshStatus();
    }
  }

  async function refreshAll() {
    setRefreshButtonsBusy(true);
    try {
      const res = await api("/api/refresh", { method: "POST" });
      if (res?.counts) applyCounts(res.counts);
      try {
        sessionStorage.setItem(REFRESH_PENDING_KEY, "1");
      } catch (_) {}
      scheduleRefreshPoll();
    } catch (err) {
      clearRefreshPending();
      toast(err.message, { type: "error" });
    }
  }

  async function refreshCurrent(triggerBtn) {
    const btn = triggerBtn || qs("#btn-refresh");
    const feedId = btn?.dataset.feedId;
    if (feedId) {
      await refreshFeed(feedId, btn);
    } else {
      await refreshAll(btn);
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

  function setKeepUnread(article, keep) {
    if (keep) {
      article.dataset.keepUnread = "true";
      article.classList.add("is-keep-unread");
    } else {
      delete article.dataset.keepUnread;
      article.classList.remove("is-keep-unread");
    }
  }

  function cancelPendingRead(entryId) {
    if (!entryId || !pendingReadIds.has(entryId)) return;
    pendingReadIds.delete(entryId);
    pendingReadMeta.delete(entryId);
    if (pendingReadIds.size === 0 && readFlushTimer) {
      window.clearTimeout(readFlushTimer);
      readFlushTimer = 0;
    }
  }

  function queueMarkRead(article) {
    if (!article) return;
    const entryId = article.dataset.entryId;
    if (!entryId) return;
    if (article.dataset.read === "true") return;
    if (article.dataset.keepUnread === "true") return;

    const feedId = article.dataset.feedId || "";
    updateEntryReadDom(article, true);
    adjustUnreadCountsOptimistic(feedId, -1);

    pendingReadIds.add(entryId);
    pendingReadMeta.set(entryId, feedId);
    if (readFlushTimer) window.clearTimeout(readFlushTimer);
    readFlushTimer = window.setTimeout(() => {
      flushPendingReads();
    }, READ_BATCH_DEBOUNCE_MS);
  }

  async function flushPendingReads({ keepalive = false } = {}) {
    if (readFlushTimer) {
      window.clearTimeout(readFlushTimer);
      readFlushTimer = 0;
    }
    if (pendingReadIds.size === 0) return;

    const ids = Array.from(pendingReadIds);
    const meta = new Map(ids.map((id) => [id, pendingReadMeta.get(id) || ""]));
    pendingReadIds.clear();
    for (const id of ids) pendingReadMeta.delete(id);

    if (keepalive) {
      try {
        fetch("/api/entries/read", {
          method: "POST",
          keepalive: true,
          headers: Object.assign(
            {
              Accept: "application/json",
              "Content-Type": "application/json",
            },
            CSRF_TOKEN ? { "X-CSRF-Token": CSRF_TOKEN } : {}
          ),
          body: JSON.stringify({ entry_ids: ids, is_read: true }),
        }).catch(() => {});
      } catch (_) {}
      return;
    }

    try {
      const res = await api("/api/entries/read", {
        method: "POST",
        body: { entry_ids: ids, is_read: true },
      });
      if (pendingReadIds.size === 0) applyCounts(res.counts);
    } catch (err) {
      for (const id of ids) {
        const article = qs(`.entry[data-entry-id="${CSS.escape(id)}"]`);
        if (article && article.dataset.read === "true") {
          updateEntryReadDom(article, false);
          adjustUnreadCountsOptimistic(meta.get(id) || article.dataset.feedId, 1);
        }
      }
      toast(err.message, { type: "error" });
    }
  }

  async function toggleEntryRead(article, forceRead = null, { fromUserToggle = false } = {}) {
    const entryId = article?.dataset.entryId;
    if (!entryId) return;
    const currentlyRead = article.dataset.read === "true";
    const targetRead = forceRead === null ? !currentlyRead : forceRead;
    if (targetRead === currentlyRead) return;

    cancelPendingRead(entryId);

    if (fromUserToggle) {
      setKeepUnread(article, !targetRead);
    }

    const delta = targetRead ? -1 : 1;
    updateEntryReadDom(article, targetRead);
    adjustUnreadCountsOptimistic(article.dataset.feedId, delta);

    try {
      const res = await api("/api/entries/read", {
        method: "POST",
        body: { entry_ids: [entryId], is_read: targetRead },
      });
      applyCounts(res.counts);
    } catch (err) {
      updateEntryReadDom(article, currentlyRead);
      adjustUnreadCountsOptimistic(article.dataset.feedId, -delta);
      if (fromUserToggle) {
        setKeepUnread(article, !currentlyRead);
      }
      toast(err.message, { type: "error" });
    }
  }

  function applyFullTextMode(article, btn, bodyEl, mode, html) {
    // XSS-SAFETY: Both cached original HTML and extracted full_text_html come from server-sanitized `SanitizedHtml`.
    if (bodyEl && typeof html === "string") {
      bodyEl.innerHTML = html;
    }
    const showingFull = mode === "full";
    article.dataset.bodyMode = showingFull ? "full" : "feed";
    article.classList.toggle("is-showing-full-text", showingFull);
    if (btn) {
      btn.textContent = showingFull ? "Show original" : "Show full text";
      btn.classList.toggle("is-active", showingFull);
    }
  }

  function maybeAutoFetchFullText(article) {
    if (!article) return;
    if (article.dataset.autoFullText !== "true") return;
    if (article.dataset.hasFullText === "true") return;
    if (!article.dataset.url) return;
    if (fullTextInFlight.has(article)) return;
    if (autoFullTextAttempted.has(article)) return;
    autoFullTextAttempted.add(article);
    fetchEntryFullText(article, null, { silent: true });
  }

  async function fetchEntryFullText(article, triggerBtn = null, { silent = false } = {}) {
    const entryId = article?.dataset.entryId;
    if (!entryId) return;
    if (fullTextInFlight.has(article)) return;

    const btn = triggerBtn || qs('[data-action="full-text"]', article);
    const bodyEl = qs(".entry-body", article);
    if (!bodyEl) return;

    const cached = entryBodyCache.get(article);
    if (cached && cached.fullTextHtml) {
      const nextMode = cached.showing === "full" ? "original" : "full";
      cached.showing = nextMode;
      applyFullTextMode(
        article,
        btn,
        bodyEl,
        nextMode,
        nextMode === "full" ? cached.fullTextHtml : cached.originalHtml
      );
      if (!silent) {
        toast(nextMode === "full" ? "Showing full article" : "Showing original feed content", {
          duration: 2000,
        });
      }
      return;
    }

    if (article.dataset.hasFullText === "true" && !cached) {
      if (!silent) {
        toast("Full article is already loaded for this entry", { duration: 2500 });
      }
      return;
    }

    if (!article.dataset.url) {
      if (!silent) {
        toast("This entry has no URL to extract", { type: "error" });
      }
      return;
    }

    const originalHtml = bodyEl.innerHTML;
    const prevBtnText = btn?.textContent || "Full text";
    fullTextInFlight.add(article);
    if (btn) {
      btn.disabled = true;
      btn.textContent = "Extracting…";
    }
    try {
      const res = await api(`/api/entries/${encodeURIComponent(entryId)}/full-text`, {
        method: "POST",
      });
      if (!res || !res.full_text_html) {
        throw new Error("Extractor returned empty article content");
      }
      entryBodyCache.set(article, {
        originalHtml,
        fullTextHtml: res.full_text_html,
        showing: "full",
      });
      article.dataset.hasFullText = "true";
      applyFullTextMode(article, btn, bodyEl, "full", res.full_text_html);
      if (!silent) {
        toast("Full article extracted (press f to toggle original)", { duration: 3000 });
      }
    } catch (err) {
      if (btn) btn.textContent = prevBtnText;
      if (!silent) {
        toast(`Full-text failed: ${err.message}`, { type: "error" });
      }
    } finally {
      fullTextInFlight.delete(article);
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

  async function markScopeRead(scope, fetchedAtLte) {
    if (!scope || scopesMarkingRead.has(scope)) return;
    scopesMarkingRead.add(scope);
    try {
      await flushPendingReads();

      const res = await api("/api/stream/mark-all-read", {
        method: "POST",
        body: { scope, fetched_at_lte: fetchedAtLte },
      });
      applyCounts(res.counts);
      const affected = res.affected_entry_ids || [];
      for (const id of affected) {
        cancelPendingRead(id);
        const article = qs(`.entry[data-entry-id="${CSS.escape(id)}"]`);
        if (article) {
          setKeepUnread(article, false);
          updateEntryReadDom(article, true);
        }
      }
      if (affected.length === 0) {
        toast("Nothing to mark read");
      } else {
        toast(`Marked ${affected.length} ${affected.length === 1 ? "entry" : "entries"} read`, {
          actionLabel: "Undo",
          duration: 6000,
          onAction: async () => {
            try {
              for (const id of affected) cancelPendingRead(id);
              const undoRes = await api("/api/entries/read", {
                method: "POST",
                body: { entry_ids: affected, is_read: false },
              });
              applyCounts(undoRes.counts);
              for (const id of affected) {
                cancelPendingRead(id);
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
    } finally {
      scopesMarkingRead.delete(scope);
    }
  }

  async function markAllRead() {
    const container = qs("#stream-container");
    if (!container) return;
    const scope = currentScopeSpec();
    const fetchedAtLte = Number(container.dataset.snapshotAt || Date.now());
    await markScopeRead(scope, fetchedAtLte);
  }

  function initUnreadCountClickToMarkRead() {
    document.addEventListener("click", (event) => {
      const el = event.target instanceof Element ? event.target : event.target?.parentElement;
      const badge = el?.closest("[data-mark-read-scope]");
      if (!badge) return;
      const scope = badge.dataset.markReadScope || "";
      if (!scope) return;
      if (badge.classList.contains("is-zero") || parseBadgeCount(badge) <= 0) {
        return;
      }

      event.preventDefault();
      event.stopPropagation();

      const container = getStreamContainer();
      const fetchedAtLte =
        container && currentScopeSpec() === scope
          ? Number(container.dataset.snapshotAt) || Date.now()
          : Date.now();
      markScopeRead(scope, fetchedAtLte);
    });
  }

  async function loadMoreEntries(btn = qs("#btn-load-more")) {
    const container = qs("#stream-container");
    const list = qs("#entries-list");
    if (!container || !list || !btn || isLoadingMore) return;
    const offset = btn.dataset.nextOffset || "0";
    const params = new URLSearchParams({
      scope: currentScopeSpec(),
      view: container.dataset.view || "expanded",
      filter: container.dataset.filter || "unread",
      sort: container.dataset.sort || "newest",
      offset,
    });
    isLoadingMore = true;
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
        if (loadMoreObserver) {
          loadMoreObserver.disconnect();
          loadMoreObserver = null;
        }
        btn.closest(".load-more-wrap")?.remove();
      }
    } catch (err) {
      btn.disabled = false;
      btn.textContent = "Load more entries";
      toast(err.message, { type: "error" });
    } finally {
      isLoadingMore = false;
    }
  }

  function initInfiniteScroll() {
    const btn = qs("#btn-load-more");
    const pane = qs("#main-content");
    if (!btn || !pane || typeof window.IntersectionObserver !== "function") return;
    loadMoreObserver = new IntersectionObserver(
      (entries) => {
        for (const entry of entries) {
          if (entry.isIntersecting) {
            loadMoreEntries(btn);
            break;
          }
        }
      },
      {
        root: pane,
        rootMargin: "300px 0px",
        threshold: 0,
      }
    );
    loadMoreObserver.observe(btn);
  }

  /* Stream Navigation & Scroll-to-Mark-Read Engine */
  function getStreamContainer() {
    return qs("#stream-container");
  }

  function getStreamView() {
    return getStreamContainer()?.dataset.view || "expanded";
  }

  function getReadingPane() {
    return qs("#main-content");
  }

  function getEntries() {
    const list = qs("#entries-list");
    return list ? qsa(".entry", list) : [];
  }

  function getActiveEntry(entries = getEntries()) {
    return entries.find((el) => el.classList.contains("is-active")) || null;
  }

  function setEntryExpanded(article, expanded) {
    if (!article) return;
    const expandable = qs(".entry-expandable", article);
    if (!expandable) return;
    article.dataset.expanded = String(expanded);
    article.classList.toggle("is-expanded", expanded);
    article.classList.toggle("is-collapsed", !expanded);
    expandable.hidden = !expanded;
    if (expanded) {
      maybeAutoFetchFullText(article);
    }
  }

  function collapseOtherEntries(entries, exceptArticle) {
    for (const el of entries) {
      if (el !== exceptArticle && el.dataset.expanded === "true") {
        setEntryExpanded(el, false);
      }
    }
  }

  function setActiveEntry(target, entries = getEntries()) {
    const wasActive = Boolean(target && target.classList.contains("is-active"));
    for (const el of entries) {
      if (el === target) el.classList.add("is-active");
      else el.classList.remove("is-active");
    }
    if (target && !wasActive && getStreamView() === "expanded") {
      maybeAutoFetchFullText(target);
    }
  }

  function suppressScrollRead(durationMs = SUPPRESS_SCROLL_MS) {
    suppressScrollReadUntil = Date.now() + durationMs;
  }

  function scrollEntryIntoView(article, { alignTop = true } = {}) {
    const pane = getReadingPane();
    if (!pane || !article) return;
    const paneRect = pane.getBoundingClientRect();
    const rect = article.getBoundingClientRect();
    if (alignTop || rect.top < paneRect.top) {
      const targetTop = Math.max(0, pane.scrollTop + (rect.top - paneRect.top) - SCROLL_TOP_MARGIN_PX);
      pane.scrollTo({ top: targetTop, behavior: "auto" });
    } else if (rect.bottom > paneRect.bottom) {
      const targetTop = pane.scrollTop + (rect.bottom - paneRect.bottom) + SCROLL_TOP_MARGIN_PX;
      pane.scrollTo({ top: targetTop, behavior: "auto" });
    }
  }

  function maybeAutoLoadMore(entries, targetIndex) {
    if (entries.length - 1 - targetIndex <= LOAD_MORE_LOOKAHEAD) {
      const btn = qs("#btn-load-more");
      if (btn) loadMoreEntries(btn);
    }
  }

  function navigateEntry(delta, { expand = true, markRead = true } = {}) {
    if (!getStreamContainer()) return;
    const entries = getEntries();
    if (entries.length === 0) return;

    const view = getStreamView();
    const current = getActiveEntry(entries);
    const currentIdx = current ? entries.indexOf(current) : -1;

    let targetIdx;
    if (currentIdx === -1) {
      targetIdx = delta >= 0 ? 0 : entries.length - 1;
    } else {
      targetIdx = Math.max(0, Math.min(entries.length - 1, currentIdx + delta));
    }

    const target = entries[targetIdx];
    const shouldSuppress = delta < 0 || !markRead;
    if (shouldSuppress) suppressScrollRead();

    setActiveEntry(target, entries);

    if (view === "list" && expand) {
      collapseOtherEntries(entries, target);
      setEntryExpanded(target, true);
    }

    scrollEntryIntoView(target, { alignTop: expand || view === "expanded" });

    if (markRead) {
      queueMarkRead(target);
    }

    if (delta > 0) {
      maybeAutoLoadMore(entries, targetIdx);
    }
  }

  function spaceScroll(direction) {
    if (!getStreamContainer()) return;
    const entries = getEntries();
    const pane = getReadingPane();
    if (entries.length === 0 || !pane) return;

    const view = getStreamView();
    const active = getActiveEntry(entries);
    if (!active) {
      navigateEntry(direction > 0 ? 1 : -1, { expand: true, markRead: true });
      return;
    }

    if (direction > 0 && view === "list" && active.dataset.expanded !== "true") {
      collapseOtherEntries(entries, active);
      setEntryExpanded(active, true);
      scrollEntryIntoView(active, { alignTop: true });
      queueMarkRead(active);
      return;
    }

    const paneRect = pane.getBoundingClientRect();
    const activeRect = active.getBoundingClientRect();
    const baseStep = Math.max(120, Math.floor(pane.clientHeight * SCROLL_STEP_RATIO));

    if (direction > 0) {
      const atEntryBottom = activeRect.bottom <= paneRect.bottom + BOTTOM_EPSILON_PX;
      const atPaneBottom = pane.scrollTop + pane.clientHeight >= pane.scrollHeight - 2;
      if (atEntryBottom || atPaneBottom) {
        const idx = entries.indexOf(active);
        if (idx < entries.length - 1) {
          navigateEntry(1, { expand: true, markRead: true });
        } else {
          maybeAutoLoadMore(entries, idx);
        }
        return;
      }
      const distanceToBottom = activeRect.bottom - paneRect.bottom + 8;
      const step = Math.min(baseStep, Math.max(1, distanceToBottom));
      pane.scrollTo({ top: pane.scrollTop + step, behavior: "auto" });
      return;
    }

    const atEntryTop = activeRect.top >= paneRect.top - TOP_EPSILON_PX;
    const atPaneTop = pane.scrollTop <= 2;
    suppressScrollRead();
    if (atEntryTop || atPaneTop) {
      const idx = entries.indexOf(active);
      if (idx > 0) {
        navigateEntry(-1, { expand: true, markRead: true });
      }
      return;
    }
    const distanceToTop = paneRect.top - activeRect.top + SCROLL_TOP_MARGIN_PX;
    const step = Math.min(baseStep, Math.max(1, distanceToTop));
    pane.scrollTo({ top: Math.max(0, pane.scrollTop - step), behavior: "auto" });
  }

  function toggleActiveEntryExpanded() {
    if (!getStreamContainer() || getStreamView() !== "list") return;
    const entries = getEntries();
    const active = getActiveEntry(entries);
    if (!active) return;

    const willExpand = active.dataset.expanded !== "true";
    setEntryExpanded(active, willExpand);
    if (willExpand) {
      scrollEntryIntoView(active, { alignTop: true });
      queueMarkRead(active);
    }
  }

  function openActiveEntryOriginal() {
    if (!getStreamContainer()) return;
    const active = getActiveEntry();
    if (!active) return;
    const url = active.dataset.url;
    if (!url) {
      toast("This entry has no original URL", { type: "info", duration: 2500 });
      return;
    }
    window.open(url, "_blank", "noopener,noreferrer");
  }

  function switchViewMode(mode) {
    if (!getStreamContainer() || getStreamView() === mode) return;
    const link = qs(`[data-view-link="${mode}"]`);
    if (link && link.href) {
      flushPendingReads({ keepalive: true });
      window.location.assign(link.href);
    }
  }

  function handleExpandedScroll() {
    const container = getStreamContainer();
    if (!container || container.dataset.view !== "expanded") return;
    if (Date.now() < suppressScrollReadUntil) return;

    const pane = getReadingPane();
    if (!pane) return;
    const entries = getEntries();
    if (entries.length === 0) return;

    const paneRect = pane.getBoundingClientRect();
    const thresholdY = paneRect.top + READING_LINE_PX;
    let candidateActive = null;

    for (const entry of entries) {
      const rect = entry.getBoundingClientRect();
      if (rect.top <= thresholdY) {
        candidateActive = entry;
        queueMarkRead(entry);
      } else {
        break;
      }
    }

    if (candidateActive && !candidateActive.classList.contains("is-active")) {
      setActiveEntry(candidateActive, entries);
    }
  }

  function initScrollTracking() {
    const pane = getReadingPane();
    if (!pane || !getStreamContainer()) return;

    if (getStreamView() === "expanded") {
      const initialActive = getActiveEntry();
      if (initialActive) {
        maybeAutoFetchFullText(initialActive);
      }
    }

    pane.addEventListener(
      "scroll",
      () => {
        if (scrollRafId) return;
        scrollRafId = window.requestAnimationFrame(() => {
          scrollRafId = 0;
          handleExpandedScroll();
        });
      },
      { passive: true }
    );

    window.addEventListener("pagehide", () => flushPendingReads({ keepalive: true }));
    document.addEventListener("visibilitychange", () => {
      if (document.visibilityState === "hidden") {
        flushPendingReads({ keepalive: true });
      }
    });
  }

  /* `g` Chord Indicator & Navigation */
  function showChordIndicator(text) {
    const el = qs("#chord-indicator");
    if (!el) return;
    el.textContent = "";
    const kbd = document.createElement("kbd");
    kbd.textContent = "g";
    const span = document.createElement("span");
    span.textContent = text;
    el.append(kbd, span);
    el.hidden = false;
  }

  function clearChord() {
    pendingChord = null;
    if (chordTimer) {
      window.clearTimeout(chordTimer);
      chordTimer = 0;
    }
    const el = qs("#chord-indicator");
    if (el) el.hidden = true;
  }

  function startGChord() {
    clearChord();
    pendingChord = "g";
    showChordIndicator("→ h Home · a All Items");
    chordTimer = window.setTimeout(clearChord, CHORD_TIMEOUT_MS);
  }

  /* Keyboard Shortcut Dispatcher */
  function isEditableElement(el) {
    if (!el || el.nodeType !== 1) return false;
    if (el.isContentEditable) return true;
    const tag = el.tagName;
    if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return true;
    return Boolean(
      el.closest('[contenteditable=""], [contenteditable="true"], [contenteditable="plaintext-only"]')
    );
  }

  function closeOpenSettingsPopovers() {
    let closed = false;
    for (const details of qsa("details.settings-popover[open]")) {
      details.open = false;
      closed = true;
    }
    return closed;
  }

  function clearSuppressedShortcutChar() {
    suppressedShortcutKey = null;
    if (suppressedShortcutTimer) {
      window.clearTimeout(suppressedShortcutTimer);
      suppressedShortcutTimer = 0;
    }
  }

  function suppressNextShortcutChar(key) {
    clearSuppressedShortcutChar();
    suppressedShortcutKey = key;
    suppressedShortcutTimer = window.setTimeout(clearSuppressedShortcutChar, 120);
  }

  function handleEscape() {
    if (closeContextMenu({ restoreFocus: true })) return true;
    clearChord();
    if (activeOpenModal()) {
      closeModals();
      return true;
    }
    if (closeOpenSettingsPopovers()) return true;
    const shell = qs(".app-shell");
    if (shell?.classList.contains("sidebar-open-mobile")) {
      closeMobileSidebar();
      return true;
    }
    const active = document.activeElement;
    if (active && isEditableElement(active) && typeof active.blur === "function") {
      active.blur();
      return true;
    }
    return false;
  }

  function handleKeydown(event) {
    if (event.isComposing) return;

    if (event.key === "Escape") {
      if (handleEscape()) event.preventDefault();
      return;
    }

    if (event.ctrlKey || event.metaKey || event.altKey) return;
    if (isEditableElement(event.target) || isEditableElement(document.activeElement)) {
      clearChord();
      return;
    }

    const openModalEl = activeOpenModal();
    if (openModalEl) {
      if (event.key === "?" && openModalEl.id === "help-modal") {
        event.preventDefault();
        closeModals();
      }
      return;
    }

    if (isContextMenuOpen()) return;

    const key = event.key;
    if (pendingChord === "g") {
      clearChord();
      if (key === "h" && !event.shiftKey) {
        event.preventDefault();
        flushPendingReads({ keepalive: true });
        window.location.assign("/");
        return;
      }
      if (key === "a" && !event.shiftKey) {
        event.preventDefault();
        flushPendingReads({ keepalive: true });
        window.location.assign("/stream/all");
        return;
      }
    }

    /* Global shortcuts (active on Overview, Stream, and Search pages) */
    if (key === "?") {
      event.preventDefault();
      const help = qs("#help-modal");
      if (help && !help.hidden) closeModals();
      else openModal("help-modal");
      return;
    }
    if (key === "g" && !event.shiftKey) {
      event.preventDefault();
      startGChord();
      return;
    }
    if (key === "/" && !event.shiftKey) {
      const searchInput = qs("#search-input");
      if (searchInput) {
        event.preventDefault();
        suppressNextShortcutChar(key);
        searchInput.focus();
        searchInput.select();
      }
      return;
    }
    if (key === "u" && !event.shiftKey) {
      event.preventDefault();
      toggleSidebar();
      return;
    }
    if (key === "a" && !event.shiftKey) {
      event.preventDefault();
      suppressNextShortcutChar(key);
      openSubscribeModal();
      return;
    }
    if (key === "r" && !event.shiftKey) {
      event.preventDefault();
      refreshCurrent();
      return;
    }

    /* Stream-only shortcuts */
    if (!getStreamContainer()) return;

    if (key === "j" && !event.shiftKey) {
      event.preventDefault();
      navigateEntry(1, { expand: true, markRead: true });
      return;
    }
    if (key === "k" && !event.shiftKey) {
      event.preventDefault();
      navigateEntry(-1, { expand: true, markRead: true });
      return;
    }
    if (key === " " || event.code === "Space") {
      if (event.target?.closest("a, button, summary")) return;
      event.preventDefault();
      spaceScroll(event.shiftKey ? -1 : 1);
      return;
    }
    if (key === "n" && !event.shiftKey) {
      event.preventDefault();
      navigateEntry(1, { expand: false, markRead: false });
      return;
    }
    if (key === "p" && !event.shiftKey) {
      event.preventDefault();
      navigateEntry(-1, { expand: false, markRead: false });
      return;
    }
    if ((key === "o" || key === "Enter") && !event.shiftKey) {
      if (key === "Enter" && event.target?.closest("a, button, summary")) return;
      event.preventDefault();
      toggleActiveEntryExpanded();
      return;
    }
    if (key === "m" && !event.shiftKey) {
      event.preventDefault();
      const active = getActiveEntry();
      if (active) toggleEntryRead(active, null, { fromUserToggle: true });
      return;
    }
    if (key === "v" && !event.shiftKey) {
      event.preventDefault();
      openActiveEntryOriginal();
      return;
    }
    if (key === "f" && !event.shiftKey) {
      event.preventDefault();
      const active = getActiveEntry();
      if (active) fetchEntryFullText(active);
      return;
    }
    if (key === "A" || (key === "a" && event.shiftKey)) {
      event.preventDefault();
      markAllRead();
      return;
    }
    if (key === "1" && !event.shiftKey) {
      event.preventDefault();
      switchViewMode("expanded");
      return;
    }
    if (key === "2" && !event.shiftKey) {
      event.preventDefault();
      switchViewMode("list");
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
        if (actionBtn.dataset.action === "unmute") {
          event.preventDefault();
          event.stopPropagation();
          const entryId =
            actionBtn.dataset.unmuteEntryId || article?.dataset.entryId || "";
          if (entryId) unmuteEntry(entryId, article, actionBtn);
          return;
        }
        if (actionBtn.dataset.action === "toggle-read") {
          event.preventDefault();
          toggleEntryRead(article, null, { fromUserToggle: true });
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
        setEntryExpanded(article, willExpand);
        setActiveEntry(article);
        if (willExpand) {
          queueMarkRead(article);
        }
      }
    });

    document.addEventListener("keydown", handleKeydown);
    document.addEventListener(
      "keypress",
      (event) => {
        if (suppressedShortcutKey && event.key === suppressedShortcutKey) {
          event.preventDefault();
        }
      },
      true
    );
    document.addEventListener(
      "beforeinput",
      (event) => {
        if (suppressedShortcutKey && event.data === suppressedShortcutKey) {
          event.preventDefault();
          clearSuppressedShortcutChar();
        }
      },
      true
    );
    document.addEventListener(
      "keyup",
      (event) => {
        if (suppressedShortcutKey && event.key === suppressedShortcutKey) {
          clearSuppressedShortcutChar();
        }
      },
      true
    );
  }

  function initSettingsForm() {
    const form = qs("#settings-form");
    if (!form) return;
    const errEl = qs("#settings-error");
    const saveBtn = qs("#btn-save-settings");

    form.addEventListener("submit", async (event) => {
      event.preventDefault();
      hideFormError(errEl);
      const payload = {
        default_view: qs("#settings-default-view")?.value || "expanded",
        default_filter: qs("#settings-default-filter")?.value || "unread",
        default_sort: qs("#settings-default-sort")?.value || "newest",
        reading_font: qs("#settings-reading-font")?.value || "sans",
      };
      if (saveBtn) {
        saveBtn.disabled = true;
        saveBtn.textContent = "Saving…";
      }
      try {
        const saved = await api("/api/settings", { method: "POST", body: payload });
        document.documentElement.dataset.readingFont =
          saved?.reading_font || payload.reading_font;
        closeModals();
        toast("Settings saved");
        const container = getStreamContainer();
        if (container) {
          const params = new URLSearchParams(window.location.search);
          const shouldReload =
            (!params.has("view") &&
              payload.default_view !== container.dataset.view) ||
            (!params.has("filter") &&
              payload.default_filter !== container.dataset.filter) ||
            (!params.has("sort") &&
              payload.default_sort !== container.dataset.sort);
          if (shouldReload) {
            flushPendingReads({ keepalive: true });
            window.location.reload();
          }
        }
      } catch (err) {
        showFormError(errEl, err.message);
      } finally {
        if (saveBtn) {
          saveBtn.disabled = false;
          saveBtn.textContent = "Save settings";
        }
      }
    });
  }

  function initButtons() {
    qs("#btn-settings")?.addEventListener("click", () =>
      openModal("settings-modal", { focusSelector: "#settings-default-view" })
    );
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
    refreshCurrent,
    markAllRead,
    toggleEntryRead,
    queueMarkRead,
    flushPendingReads,
    fetchEntryFullText,
    loadMoreEntries,
    navigateEntry,
    spaceScroll,
  };

  function syncUncategorizedEmptyState() {
    const section = qs(".sidebar-uncategorized");
    const list = section?.querySelector('[data-folder-feed-list=""]');
    if (!section || !list) return;
    section.classList.toggle("is-empty", !list.querySelector("li.sidebar-feed"));
  }

  function insertFeedSorted(list, feedEl) {
    const title = (feedEl.dataset.feedTitle || "").toLowerCase();
    const before = qsa(":scope > li.sidebar-feed", list).find(
      (el) =>
        el !== feedEl &&
        (el.dataset.feedTitle || "").toLowerCase().localeCompare(title) > 0
    );
    if (before) list.insertBefore(feedEl, before);
    else list.appendChild(feedEl);
  }

  function initSidebarDragDrop() {
    const sidebar = qs("#sidebar");
    if (!sidebar) return;

    const movesInFlight = new Set();
    let folderReorderInFlight = false;
    let dragState = null;
    let activeDropZone = null;
    let activeFolderDropTarget = null;
    let activeFolderDropPosition = null;
    let pendingOpenZone = null;
    let autoOpenTimer = 0;

    const folderDropPosition = (targetFolder, clientY) => {
      const refEl = targetFolder.querySelector("summary.sidebar-folder-summary") || targetFolder;
      const rect = refEl.getBoundingClientRect();
      return clientY < rect.top + rect.height / 2 ? "before" : "after";
    };

    function clearAutoOpenTimer() {
      if (autoOpenTimer) {
        window.clearTimeout(autoOpenTimer);
        autoOpenTimer = 0;
      }
      pendingOpenZone = null;
    }

    function clearFolderDropIndicator() {
      activeFolderDropTarget = null;
      activeFolderDropPosition = null;
      for (const el of qsa(".is-drop-before, .is-drop-after", sidebar)) {
        el.classList.remove("is-drop-before", "is-drop-after");
      }
    }

    function clearDropHighlight() {
      clearAutoOpenTimer();
      activeDropZone = null;
      for (const el of qsa(".is-drop-target", sidebar)) {
        el.classList.remove("is-drop-target");
      }
      clearFolderDropIndicator();
    }

    function resetDrag() {
      if (dragState?.kind === "feed" && dragState.feedEl) {
        dragState.feedEl.classList.remove("is-dragging");
      } else if (dragState?.kind === "folder" && dragState.folderEl) {
        dragState.folderEl.classList.remove("is-dragging");
      }
      dragState = null;
      sidebar.classList.remove("is-dragging-feed", "is-dragging-folder");
      clearDropHighlight();
    }

    sidebar.addEventListener("dragstart", (event) => {
      const feedEl = closestEl(event.target, "li.sidebar-feed[data-feed-id]");
      if (feedEl && sidebar.contains(feedEl)) {
        const feedId = feedEl.dataset.feedId || "";
        if (!feedId || movesInFlight.has(feedId)) {
          event.preventDefault();
          return;
        }

        resetDrag();
        dragState = {
          kind: "feed",
          feedEl,
          feedId,
          feedTitle: feedEl.dataset.feedTitle || "",
          sourceFolderId: feedEl.dataset.folderId || "",
        };
        if (event.dataTransfer) {
          event.dataTransfer.effectAllowed = "move";
          event.dataTransfer.setData("application/x-ferss-feed", feedId);
          event.dataTransfer.setData("text/plain", feedId);
        }
        feedEl.classList.add("is-dragging");
        sidebar.classList.add("is-dragging-feed");
        return;
      }

      const folderLink = closestEl(event.target, "a.sidebar-folder-link");
      if (!folderLink || !sidebar.contains(folderLink)) return;
      const folderEl = closestEl(folderLink, "details.sidebar-folder[data-folder-id]");
      if (!folderEl || !sidebar.contains(folderEl)) return;
      const folderId = folderEl.dataset.folderId || "";
      if (!folderId || folderReorderInFlight) {
        event.preventDefault();
        return;
      }

      resetDrag();
      dragState = {
        kind: "folder",
        folderEl,
        folderId,
      };
      if (event.dataTransfer) {
        event.dataTransfer.effectAllowed = "move";
        event.dataTransfer.setData("application/x-ferss-folder", folderId);
        event.dataTransfer.setData("text/plain", folderId);
      }
      folderEl.classList.add("is-dragging");
      sidebar.classList.add("is-dragging-folder");
    });

    const handleDragOver = (event) => {
      if (!dragState) return;

      if (dragState.kind === "folder") {
        const targetFolder = closestEl(event.target, "details.sidebar-folder[data-folder-id]");
        if (!targetFolder || !sidebar.contains(targetFolder) || targetFolder === dragState.folderEl) {
          clearFolderDropIndicator();
          return;
        }

        event.preventDefault();
        if (event.dataTransfer) {
          event.dataTransfer.dropEffect = "move";
        }

        const position = folderDropPosition(targetFolder, event.clientY);
        if (activeFolderDropTarget !== targetFolder || activeFolderDropPosition !== position) {
          clearFolderDropIndicator();
          activeFolderDropTarget = targetFolder;
          activeFolderDropPosition = position;
          targetFolder.classList.add(position === "before" ? "is-drop-before" : "is-drop-after");
        }
        return;
      }

      const zone = closestEl(event.target, "[data-drop-folder-id]");
      if (!zone || !sidebar.contains(zone)) return;

      event.preventDefault();
      if (event.dataTransfer) {
        event.dataTransfer.dropEffect = "move";
      }

      if (activeDropZone !== zone) {
        if (activeDropZone) activeDropZone.classList.remove("is-drop-target");
        activeDropZone = zone;
        zone.classList.add("is-drop-target");
        clearAutoOpenTimer();

        if (zone.matches("details.sidebar-folder:not([open])")) {
          pendingOpenZone = zone;
          autoOpenTimer = window.setTimeout(() => {
            if (pendingOpenZone === zone && dragState?.kind === "feed") {
              zone.open = true;
            }
            autoOpenTimer = 0;
            pendingOpenZone = null;
          }, FOLDER_AUTO_OPEN_MS);
        }
      }
    };

    sidebar.addEventListener("dragenter", handleDragOver);
    sidebar.addEventListener("dragover", handleDragOver);

    sidebar.addEventListener("dragleave", (event) => {
      if (!dragState) return;

      if (dragState.kind === "folder") {
        const targetFolder = closestEl(event.target, "details.sidebar-folder[data-folder-id]");
        if (!targetFolder || !sidebar.contains(targetFolder)) return;
        if (event.relatedTarget && targetFolder.contains(event.relatedTarget)) return;
        targetFolder.classList.remove("is-drop-before", "is-drop-after");
        if (activeFolderDropTarget === targetFolder) {
          activeFolderDropTarget = null;
          activeFolderDropPosition = null;
        }
        return;
      }

      const zone = closestEl(event.target, "[data-drop-folder-id]");
      if (!zone || !sidebar.contains(zone)) return;
      if (event.relatedTarget && zone.contains(event.relatedTarget)) return;
      zone.classList.remove("is-drop-target");
      if (activeDropZone === zone) activeDropZone = null;
      if (pendingOpenZone === zone) clearAutoOpenTimer();
    });

    sidebar.addEventListener("dragend", () => {
      resetDrag();
    });

    sidebar.addEventListener("drop", async (event) => {
      if (!dragState) return;

      if (dragState.kind === "folder") {
        const targetFolder = closestEl(event.target, "details.sidebar-folder[data-folder-id]");
        const folderList = qs("[data-folder-list]", sidebar);
        if (
          !targetFolder ||
          !sidebar.contains(targetFolder) ||
          targetFolder === dragState.folderEl ||
          !folderList
        ) {
          resetDrag();
          return;
        }

        event.preventDefault();
        const { folderEl } = dragState;
        const position =
          activeFolderDropTarget === targetFolder && activeFolderDropPosition
            ? activeFolderDropPosition
            : folderDropPosition(targetFolder, event.clientY);
        resetDrag();

        if (folderReorderInFlight) return;

        const prevOrder = qsa(":scope > details.sidebar-folder", folderList);
        const prevIds = prevOrder.map((el) => el.dataset.folderId || "");
        if (position === "before") {
          folderList.insertBefore(folderEl, targetFolder);
        } else {
          folderList.insertBefore(folderEl, targetFolder.nextSibling);
        }

        const folderIds = qsa(":scope > details.sidebar-folder[data-folder-id]", folderList).map(
          (el) => el.dataset.folderId || ""
        );
        const unchanged =
          folderIds.length === prevIds.length &&
          folderIds.every((id, idx) => id === prevIds[idx]);
        if (unchanged) return;

        folderReorderInFlight = true;
        folderEl.setAttribute("aria-busy", "true");
        try {
          const res = await api("/api/folders/reorder", {
            method: "POST",
            body: { folder_ids: folderIds },
          });
          if (res?.counts) applyCounts(res.counts);
          toast("Folder order saved");
        } catch (err) {
          for (const el of prevOrder) {
            folderList.appendChild(el);
          }
          toast(err.message, { type: "error" });
        } finally {
          folderReorderInFlight = false;
          folderEl.removeAttribute("aria-busy");
        }
        return;
      }

      const zone = closestEl(event.target, "[data-drop-folder-id]");
      if (!zone || !sidebar.contains(zone)) {
        resetDrag();
        return;
      }

      event.preventDefault();
      const { feedEl, feedId, feedTitle, sourceFolderId } = dragState;
      const targetFolderId = zone.dataset.dropFolderId || "";
      const targetFolderName = zone.dataset.dropFolderName || "Uncategorized";
      resetDrag();

      if (targetFolderId === sourceFolderId || movesInFlight.has(feedId)) return;

      const targetList = zone.querySelector("[data-folder-feed-list]");
      if (!targetList) return;

      const originalParent = feedEl.parentNode;

      insertFeedSorted(targetList, feedEl);
      feedEl.dataset.folderId = targetFolderId;
      if (zone.matches("details.sidebar-folder")) {
        zone.open = true;
      }
      syncUncategorizedEmptyState();

      movesInFlight.add(feedId);
      feedEl.setAttribute("aria-busy", "true");
      try {
        const res = await api(`/api/feeds/${encodeURIComponent(feedId)}`, {
          method: "PATCH",
          body: { folder_id: targetFolderId || null },
        });
        if (res?.counts) applyCounts(res.counts);
        const settingsForm = qs("#feed-settings-form");
        if (settingsForm?.dataset.feedId === feedId) {
          const folderSelect = qs('select[name="folder_id"]', settingsForm);
          if (folderSelect) folderSelect.value = targetFolderId;
        }
        toast(`Moved "${feedTitle}" to ${targetFolderName}`);
      } catch (err) {
        if (originalParent) {
          insertFeedSorted(originalParent, feedEl);
        }
        feedEl.dataset.folderId = sourceFolderId;
        syncUncategorizedEmptyState();
        toast(err.message, { type: "error" });
      } finally {
        movesInFlight.delete(feedId);
        feedEl.removeAttribute("aria-busy");
      }
    });
  }

  function initSidebarContextMenu() {
    const sidebar = qs("#sidebar");
    const menu = qs("#sidebar-context-menu");
    if (!sidebar || !menu) return;

    const foldersDeletingInFlight = new Set();
    const enabledItems = () => qsa(".context-menu-item:not(:disabled)", menu);

    function appendSeparator() {
      const sep = document.createElement("div");
      sep.className = "context-menu-sep";
      sep.setAttribute("role", "separator");
      menu.appendChild(sep);
    }

    function appendItem({ label, disabled = false, danger = false, onSelect }) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = danger ? "context-menu-item is-danger" : "context-menu-item";
      btn.setAttribute("role", "menuitem");
      btn.textContent = label;
      btn.disabled = disabled;
      btn.addEventListener("click", (event) => {
        event.preventDefault();
        event.stopPropagation();
        if (disabled) return;
        closeContextMenu();
        onSelect();
      });
      menu.appendChild(btn);
    }

    function showMenuAt(clientX, clientY, triggerEl) {
      clearChord();
      contextMenuTrigger = triggerEl || null;
      menu.hidden = false;
      menu.style.visibility = "hidden";
      menu.style.left = "0px";
      menu.style.top = "0px";
      const rect = menu.getBoundingClientRect();
      const pad = 8;
      const x = Math.max(pad, Math.min(clientX, window.innerWidth - rect.width - pad));
      const y = Math.max(pad, Math.min(clientY, window.innerHeight - rect.height - pad));
      menu.style.left = `${x}px`;
      menu.style.top = `${y}px`;
      menu.style.visibility = "";
      const items = enabledItems();
      if (items.length > 0) items[0].focus();
    }

    function markScopeWithSnapshot(scope) {
      const container = getStreamContainer();
      const fetchedAtLte =
        container && currentScopeSpec() === scope
          ? Number(container.dataset.snapshotAt) || Date.now()
          : Date.now();
      markScopeRead(scope, fetchedAtLte);
    }

    function openFolderMenu(folderEl, event) {
      const folderId = folderEl.dataset.folderId || "";
      if (!folderId) return;
      const labelEl = qs("summary.sidebar-folder-summary .sidebar-label", folderEl);
      const folderName = folderEl.dataset.dropFolderName || labelEl?.textContent?.trim() || "Folder";
      const unreadCount = Number.parseInt(folderEl.dataset.unreadCount || "0", 10) || 0;
      const triggerLink = qs("a.sidebar-folder-link", folderEl) || folderEl;

      menu.textContent = "";
      appendItem({
        label: "Mark folder as read",
        disabled: unreadCount <= 0,
        onSelect: () => markScopeWithSnapshot(`folder:${folderId}`),
      });
      appendItem({
        label: "Rename folder…",
        onSelect: () => {
          openRenameModal({
            title: "Rename folder",
            label: "Folder name",
            value: folderName,
            required: true,
            onSubmit: async (name) => {
              const res = await api(`/api/folders/${encodeURIComponent(folderId)}`, {
                method: "PATCH",
                body: { name },
              });
              const nextName = res?.folder?.name || name;
              if (labelEl) labelEl.textContent = nextName;
              folderEl.dataset.dropFolderName = nextName;
              const escapedId = CSS.escape(folderId);
              const subOpt = qs(`#subscribe-folder option[value="${escapedId}"]`);
              if (subOpt) subOpt.textContent = nextName;
              const feedOpt = qs(`#feed-folder-select option[value="${escapedId}"]`);
              if (feedOpt) feedOpt.textContent = nextName;
              for (const link of qsa(`td.folder-cell a[href="/stream/folder/${escapedId}"]`)) {
                link.textContent = nextName;
              }
              const container = getStreamContainer();
              if (container?.dataset.scope === "folder" && container.dataset.scopeId === folderId) {
                const heading = qs(".stream-header .page-title");
                if (heading) heading.textContent = nextName;
                const renameInput = qs("#folder-rename-input");
                if (renameInput) renameInput.value = nextName;
                document.title = `${nextName} — ferss`;
              }
              toast("Folder renamed");
            },
          });
        },
      });
      appendSeparator();
      appendItem({
        label: "Delete folder (move feeds to Uncategorized)",
        disabled: foldersDeletingInFlight.has(folderId),
        danger: true,
        onSelect: async () => {
          if (foldersDeletingInFlight.has(folderId)) return;
          foldersDeletingInFlight.add(folderId);
          folderEl.setAttribute("aria-busy", "true");
          try {
            const res = await api(`/api/folders/${encodeURIComponent(folderId)}`, {
              method: "DELETE",
            });
            const folderFeedList = qs("[data-folder-feed-list]", folderEl);
            const uncatList = qs('[data-folder-feed-list=""]', sidebar);
            if (folderFeedList && uncatList) {
              for (const feedEl of qsa("li.sidebar-feed", folderFeedList)) {
                insertFeedSorted(uncatList, feedEl);
                feedEl.dataset.folderId = "";
              }
            }
            syncUncategorizedEmptyState();
            const folderList = folderEl.closest("[data-folder-list]");
            folderEl.remove();
            if (folderList && !folderList.querySelector("details.sidebar-folder")) {
              folderList.closest(".sidebar-section")?.remove();
            }
            const escapedId = CSS.escape(folderId);
            qs(`#subscribe-folder option[value="${escapedId}"]`)?.remove();
            qs(`#feed-folder-select option[value="${escapedId}"]`)?.remove();
            for (const link of qsa(`td.folder-cell a[href="/stream/folder/${escapedId}"]`)) {
              const muted = document.createElement("span");
              muted.className = "muted";
              muted.textContent = "Uncategorized";
              link.replaceWith(muted);
            }
            applyCounts(res?.counts);
            toast(`Deleted "${folderName}" — feeds moved to Uncategorized`);
            if (window.location.pathname === `/stream/folder/${folderId}`) {
              flushPendingReads({ keepalive: true });
              window.location.assign("/");
            }
          } catch (err) {
            toast(err.message, { type: "error" });
          } finally {
            foldersDeletingInFlight.delete(folderId);
            folderEl.removeAttribute("aria-busy");
          }
        },
      });

      event.preventDefault();
      showMenuAt(event.clientX, event.clientY, triggerLink);
    }

    function openFeedMenu(feedEl, event) {
      const feedId = feedEl.dataset.feedId || "";
      if (!feedId) return;
      const feedTitle = feedEl.dataset.feedTitle || qs(".sidebar-label", feedEl)?.textContent?.trim() || "Feed";
      const folderId = feedEl.dataset.folderId || "";
      const siteUrl = feedEl.dataset.siteUrl || "";
      const unreadCount = Number.parseInt(feedEl.dataset.unreadCount || "0", 10) || 0;
      const feedLink = qs("a.sidebar-feed-link", feedEl) || feedEl;

      menu.textContent = "";
      appendItem({
        label: "Mark feed as read",
        disabled: unreadCount <= 0,
        onSelect: () => markScopeWithSnapshot(`feed:${feedId}`),
      });
      appendItem({
        label: "Refresh feed",
        onSelect: async () => {
          try {
            const res = await api(`/api/feeds/${encodeURIComponent(feedId)}/refresh`, {
              method: "POST",
            });
            applyCounts(res?.counts);
            const outcome = res?.outcome;
            if (outcome?.status === "failed") {
              toast(`Refresh failed for "${feedTitle}": ${outcome.error || "unknown error"}`, {
                type: "error",
              });
            } else {
              const added = outcome?.entries_added || 0;
              toast(
                added > 0
                  ? `Refreshed "${feedTitle}" (+${added} new)`
                  : `"${feedTitle}" is up to date`
              );
            }
          } catch (err) {
            toast(err.message, { type: "error" });
          }
        },
      });
      appendItem({
        label: "Rename feed…",
        onSelect: () => {
          openRenameModal({
            title: "Rename feed",
            label: "Feed title",
            value: feedTitle,
            required: false,
            hint: "Leave blank to reset to original feed title",
            onSubmit: async (val) => {
              const res = await api(`/api/feeds/${encodeURIComponent(feedId)}`, {
                method: "PATCH",
                body: { custom_title: val || null },
              });
              const nextTitle = res?.feed?.custom_title || res?.feed?.title || val || feedTitle;
              feedEl.dataset.feedTitle = nextTitle;
              const labelEl = qs(".sidebar-label", feedEl);
              if (labelEl) labelEl.textContent = nextTitle;
              if (feedLink && feedLink.tagName === "A") {
                feedLink.title = nextTitle;
              }
              if (feedEl.parentNode) {
                insertFeedSorted(feedEl.parentNode, feedEl);
              }
              applyCounts(res?.counts);
              const container = getStreamContainer();
              if (container?.dataset.scope === "feed" && container.dataset.scopeId === feedId) {
                const heading = qs(".stream-header .page-title");
                if (heading) heading.textContent = nextTitle;
                const customInput = qs("#feed-custom-title");
                if (customInput) customInput.value = res?.feed?.custom_title || "";
                document.title = `${nextTitle} — ferss`;
              }
              toast("Feed renamed");
            },
          });
        },
      });

      if (folderId) {
        appendItem({
          label: "Remove from folder",
          onSelect: async () => {
            try {
              const res = await api(`/api/feeds/${encodeURIComponent(feedId)}`, {
                method: "PATCH",
                body: { folder_id: null },
              });
              const uncatList = qs('[data-folder-feed-list=""]', sidebar);
              if (uncatList) {
                insertFeedSorted(uncatList, feedEl);
              }
              feedEl.dataset.folderId = "";
              syncUncategorizedEmptyState();
              applyCounts(res?.counts);
              const settingsForm = qs("#feed-settings-form");
              if (settingsForm?.dataset.feedId === feedId) {
                const folderSelect = qs('select[name="folder_id"]', settingsForm);
                if (folderSelect) folderSelect.value = "";
              }
              toast(`Removed "${feedTitle}" from folder`);
            } catch (err) {
              toast(err.message, { type: "error" });
            }
          },
        });
      }

      if (siteUrl) {
        appendItem({
          label: "Open website",
          onSelect: () => {
            window.open(siteUrl, "_blank", "noopener,noreferrer");
          },
        });
      }

      appendSeparator();
      appendItem({
        label: "Unsubscribe…",
        danger: true,
        onSelect: () => {
          openConfirmModal({
            title: `Unsubscribe from "${feedTitle}"?`,
            message: "All entries from this feed will be removed from your reader.",
            confirmLabel: "Unsubscribe",
            onConfirm: async () => {
              const res = await api(`/api/feeds/${encodeURIComponent(feedId)}`, {
                method: "DELETE",
              });
              feedEl.remove();
              syncUncategorizedEmptyState();
              applyCounts(res?.counts);
              toast(`Unsubscribed from "${feedTitle}"`);
              if (window.location.pathname === `/stream/feed/${feedId}`) {
                flushPendingReads({ keepalive: true });
                window.location.assign("/");
              }
            },
          });
        },
      });

      event.preventDefault();
      showMenuAt(event.clientX, event.clientY, feedLink);
    }

    sidebar.addEventListener("contextmenu", (event) => {
      const feedEl = closestEl(event.target, "li.sidebar-feed[data-feed-id]");
      if (feedEl && sidebar.contains(feedEl)) {
        openFeedMenu(feedEl, event);
        return;
      }

      const folderSummary = closestEl(event.target, "summary.sidebar-folder-summary");
      if (folderSummary && sidebar.contains(folderSummary)) {
        const folderEl = folderSummary.closest("details.sidebar-folder[data-folder-id]");
        if (folderEl && sidebar.contains(folderEl)) {
          openFolderMenu(folderEl, event);
        }
      }
    });

    menu.addEventListener("keydown", (event) => {
      if (menu.hidden) return;
      const items = enabledItems();
      if (event.key === "Tab") {
        closeContextMenu();
        return;
      }
      if (items.length === 0) return;
      const idx = items.indexOf(document.activeElement);
      if (event.key === "ArrowDown") {
        event.preventDefault();
        items[(idx + 1 + items.length) % items.length].focus();
      } else if (event.key === "ArrowUp") {
        event.preventDefault();
        items[(idx - 1 + items.length) % items.length].focus();
      } else if (event.key === "Home") {
        event.preventDefault();
        items[0].focus();
      } else if (event.key === "End") {
        event.preventDefault();
        items[items.length - 1].focus();
      }
    });

    document.addEventListener("pointerdown", (event) => {
      if (!menu.hidden && !menu.contains(event.target)) {
        closeContextMenu();
      }
    });
    document.addEventListener("click", (event) => {
      if (!menu.hidden && !menu.contains(event.target)) {
        closeContextMenu();
      }
    });
    sidebar.addEventListener("scroll", () => closeContextMenu(), { passive: true });
    qs("#main-content")?.addEventListener("scroll", () => closeContextMenu(), { passive: true });
    window.addEventListener("resize", () => closeContextMenu());
    window.addEventListener("blur", () => closeContextMenu());
  }

  async function unmuteEntry(entryId, article, triggerBtn) {
    if (!entryId) return;
    if (triggerBtn) triggerBtn.disabled = true;
    try {
      const res = await api(`/api/entries/${encodeURIComponent(entryId)}/unmute`, {
        method: "POST",
      });
      applyCounts(res?.counts);
      const container = getStreamContainer();
      if (container?.dataset.scope === "filtered") {
        if (article) article.remove();
        const list = qs("#entries-list");
        if (list && !qs(".entry", list)) {
          const empty = document.createElement("div");
          empty.className = "empty-state";
          const h2 = document.createElement("h2");
          h2.textContent = "No muted entries";
          const p = document.createElement("p");
          p.textContent =
            "Entries muted by your triage rules appear here so you can audit or unmute them.";
          const link = document.createElement("a");
          link.className = "btn";
          link.href = "/filters";
          link.textContent = "Manage filter rules";
          empty.append(h2, p, link);
          list.replaceWith(empty);
        }
      } else if (article) {
        article.dataset.filterState = "normal";
        article.classList.remove("is-muted");
        for (const badge of qsa(".triage-badge-muted", article)) badge.remove();
        for (const btn of qsa('[data-action="unmute"]', article)) btn.remove();
        qs(".entry-row", article)?.classList.remove("has-unmute");
        updateEntryReadDom(article, false);
      }
      toast("Entry unmuted and restored to unread");
    } catch (err) {
      if (triggerBtn) triggerBtn.disabled = false;
      toast(err.message, { type: "error" });
    }
  }

  function initTriageControls() {
    const addForm = qs("#triage-rule-form");
    const editForm = qs("#edit-rule-form");
    const reapplyBtn = qs("#btn-reapply-triage");
    if (!addForm && !editForm && !reapplyBtn) return;

    function bindMatcherControls({
      kindSelect,
      fieldRow,
      thresholdRow,
      thresholdInput,
      thresholdValue,
      patternLabel,
      patternInput,
      patternHint,
    }) {
      function updatePct() {
        if (!thresholdInput || !thresholdValue) return;
        const pct = Math.round((Number(thresholdInput.value) || 0.75) * 100);
        thresholdValue.textContent = `${pct}%`;
      }

      function sync() {
        if (!kindSelect) return;
        const kind = kindSelect.value;
        const showField = kind === "keyword" || kind === "regex";
        const showThreshold = kind === "semantic";
        if (fieldRow) fieldRow.hidden = !showField;
        if (thresholdRow) thresholdRow.hidden = !showThreshold;
        if (patternLabel) {
          patternLabel.textContent =
            kind === "semantic"
              ? "Criterion"
              : kind === "regex"
                ? "Regex pattern"
                : kind === "author"
                  ? "Author substring"
                  : "Keyword / phrase";
        }
        if (patternInput) {
          patternInput.placeholder =
            kind === "semantic"
              ? "e.g. Rust programming, AI security or tooling"
              : kind === "regex"
                ? "e.g. \\b\\d{2}c3\\b|chaos communication congress"
                : kind === "author"
                  ? "e.g. Editorial Bot"
                  : "e.g. sponsored";
        }
        if (patternHint) {
          patternHint.textContent =
            kind === "semantic"
              ? "Separate multiple topics with commas, semicolons, or newlines; matches if any topic meets the threshold."
              : kind === "regex"
                ? "Case-insensitive regular expression (use | for alternatives)."
                : kind === "author"
                  ? "Case-insensitive substring matched against the entry author."
                  : "Matches as a case-insensitive substring.";
        }
        updatePct();
      }

      if (kindSelect) {
        kindSelect.addEventListener("change", sync);
      }
      if (thresholdInput) {
        thresholdInput.addEventListener("input", updatePct);
      }
      sync();
      return { sync, updatePct };
    }

    const addMatcher = bindMatcherControls({
      kindSelect: qs("#rule-matcher-kind"),
      fieldRow: qs("#rule-field-row"),
      thresholdRow: qs("#rule-threshold-row"),
      thresholdInput: qs("#rule-threshold"),
      thresholdValue: qs("#rule-threshold-value"),
      patternLabel: qs("#rule-pattern-label"),
      patternInput: qs("#rule-pattern"),
      patternHint: qs("#rule-pattern-hint"),
    });

    const editMatcher = bindMatcherControls({
      kindSelect: qs("#edit-rule-matcher-kind"),
      fieldRow: qs("#edit-rule-field-row"),
      thresholdRow: qs("#edit-rule-threshold-row"),
      thresholdInput: qs("#edit-rule-threshold"),
      thresholdValue: qs("#edit-rule-threshold-value"),
      patternLabel: qs("#edit-rule-pattern-label"),
      patternInput: qs("#edit-rule-pattern"),
      patternHint: qs("#edit-rule-pattern-hint"),
    });

    function buildMatcherPayload(kind, field, pattern, threshold) {
      if (kind === "keyword") {
        return { kind: "keyword", pattern, field };
      }
      if (kind === "regex") {
        return { kind: "regex", pattern, field };
      }
      if (kind === "author") {
        return { kind: "author", pattern };
      }
      return { kind: "semantic", criterion: pattern, threshold };
    }

    function formatMatcherSummary(matcher) {
      if (!matcher) return "";
      if (matcher.kind === "keyword") {
        return `Keyword "${matcher.pattern}" in ${matcher.field}`;
      }
      if (matcher.kind === "regex") {
        return `Regex /${matcher.pattern}/ in ${matcher.field}`;
      }
      if (matcher.kind === "author") {
        return `Author "${matcher.pattern}"`;
      }
      const pct = Math.round((Number(matcher.threshold) || 0) * 100);
      return `Semantic "${matcher.criterion}" ≥ ${pct}%`;
    }

    function feedTitleForId(feedId) {
      if (!feedId) return null;
      const opt = qs(`#rule-feed-id option[value="${CSS.escape(feedId)}"]`) ||
        qs(`#edit-rule-feed-id option[value="${CSS.escape(feedId)}"]`);
      return opt ? opt.textContent : "Unknown feed";
    }

    function buildRuleRow(rule) {
      const actionIsHighlight = rule.action === "highlight";
      const matcher = rule.matcher || {};
      const matcherKind = matcher.kind || "keyword";
      const matcherField = matcher.field || "any";
      const matcherPattern =
        matcherKind === "semantic" ? matcher.criterion || "" : matcher.pattern || "";
      const matcherThreshold =
        matcherKind === "semantic" && typeof matcher.threshold === "number"
          ? matcher.threshold.toFixed(2)
          : "";

      const article = document.createElement("article");
      article.className = rule.enabled ? "rule-row" : "rule-row is-disabled";
      article.dataset.ruleId = rule.id;
      article.dataset.ruleName = rule.name;
      article.dataset.ruleFeedId = rule.feed_id || "";
      article.dataset.ruleAction = rule.action;
      article.dataset.ruleEnabled = String(Boolean(rule.enabled));
      article.dataset.ruleMatcherKind = matcherKind;
      article.dataset.ruleField = matcherField;
      article.dataset.rulePattern = matcherPattern;
      article.dataset.ruleThreshold = matcherThreshold;

      const main = document.createElement("div");
      main.className = "rule-main";

      const titleLine = document.createElement("div");
      titleLine.className = "rule-title-line";

      const nameSpan = document.createElement("span");
      nameSpan.className = "rule-name";
      nameSpan.textContent = rule.name;
      titleLine.appendChild(nameSpan);

      const badge = document.createElement("span");
      badge.className = actionIsHighlight
        ? "triage-badge triage-badge-highlight"
        : "triage-badge triage-badge-muted";
      badge.textContent = actionIsHighlight ? "Highlight" : "Mute";
      titleLine.appendChild(badge);

      if (rule.feed_id) {
        const scopePill = document.createElement("span");
        scopePill.className = "rule-scope-pill";
        scopePill.textContent = feedTitleForId(rule.feed_id) || "Unknown feed";
        titleLine.appendChild(scopePill);
      }

      if (!rule.enabled) {
        const disabledLabel = document.createElement("span");
        disabledLabel.className = "rule-disabled-label";
        disabledLabel.textContent = "Disabled";
        titleLine.appendChild(disabledLabel);
      }

      const matcherP = document.createElement("p");
      matcherP.className = "rule-matcher";
      matcherP.textContent = formatMatcherSummary(matcher);

      main.append(titleLine, matcherP);

      const actions = document.createElement("div");
      actions.className = "rule-actions";

      const editBtn = document.createElement("button");
      editBtn.type = "button";
      editBtn.className = "btn btn-sm";
      editBtn.dataset.editRuleId = rule.id;
      editBtn.textContent = "Edit";

      const toggleBtn = document.createElement("button");
      toggleBtn.type = "button";
      toggleBtn.className = "btn btn-sm";
      toggleBtn.dataset.toggleRuleId = rule.id;
      toggleBtn.dataset.ruleEnabled = String(Boolean(rule.enabled));
      toggleBtn.textContent = rule.enabled ? "Disable" : "Enable";

      const deleteBtn = document.createElement("button");
      deleteBtn.type = "button";
      deleteBtn.className = "btn btn-sm btn-danger";
      deleteBtn.dataset.deleteRuleId = rule.id;
      deleteBtn.textContent = "Delete";

      actions.append(editBtn, toggleBtn, deleteBtn);
      article.append(main, actions);
      return article;
    }

    function syncRuleGroups() {
      for (const prefix of ["global", "per-feed"]) {
        const list = qs(`#${prefix}-rules-list`);
        const empty = qs(`#${prefix}-rules-empty`);
        const countEl = qs(`#${prefix}-rules-count`);
        const count = list ? qsa(".rule-row", list).length : 0;
        if (countEl) countEl.textContent = String(count);
        if (empty) empty.hidden = count > 0;
        if (list) list.hidden = count === 0;
      }
    }

    function targetListForRule(rule) {
      return qs(rule.feed_id ? "#per-feed-rules-list" : "#global-rules-list");
    }

    function openEditRuleModal(row) {
      const idInput = qs("#edit-rule-id");
      const nameInput = qs("#edit-rule-name");
      const feedSelect = qs("#edit-rule-feed-id");
      const actionSelect = qs("#edit-rule-action");
      const kindSelect = qs("#edit-rule-matcher-kind");
      const fieldSelect = qs("#edit-rule-field");
      const patternInput = qs("#edit-rule-pattern");
      const thresholdInput = qs("#edit-rule-threshold");
      const enabledInput = qs("#edit-rule-enabled");
      const errorEl = qs("#edit-rule-error");
      if (!editForm || !idInput || !nameInput) return;

      idInput.value = row.dataset.ruleId || "";
      nameInput.value = row.dataset.ruleName || "";
      if (feedSelect) feedSelect.value = row.dataset.ruleFeedId || "";
      if (actionSelect) actionSelect.value = row.dataset.ruleAction || "mute";
      if (kindSelect) kindSelect.value = row.dataset.ruleMatcherKind || "keyword";
      if (fieldSelect) fieldSelect.value = row.dataset.ruleField || "any";
      if (patternInput) patternInput.value = row.dataset.rulePattern || "";
      if (thresholdInput) {
        thresholdInput.value = row.dataset.ruleThreshold || "0.75";
      }
      if (enabledInput) enabledInput.checked = row.dataset.ruleEnabled === "true";
      hideFormError(errorEl);
      editMatcher.sync();
      openModal("edit-rule-modal", { focusSelector: "#edit-rule-name" });
    }

    if (addForm) {
      const errorEl = qs("#triage-form-error");
      addForm.addEventListener("submit", async (event) => {
        event.preventDefault();
        hideFormError(errorEl);
        const nameInput = qs("#rule-name");
        const name = nameInput?.value.trim() || "";
        const feedId = qs("#rule-feed-id")?.value.trim() || "";
        const action = qs("#rule-action")?.value || "mute";
        const kind = qs("#rule-matcher-kind")?.value || "keyword";
        const field = qs("#rule-field")?.value || "any";
        const patternInput = qs("#rule-pattern");
        const pattern = patternInput?.value.trim() || "";
        const threshold = Number(qs("#rule-threshold")?.value || "0.75");
        const matcher = buildMatcherPayload(kind, field, pattern, threshold);

        const submitBtn = qs("#btn-add-rule");
        if (submitBtn) {
          submitBtn.disabled = true;
          submitBtn.textContent = "Adding…";
        }
        try {
          const data = await api("/api/triage/rules", {
            method: "POST",
            body: {
              name,
              feed_id: feedId || null,
              action,
              matcher,
              enabled: true,
            },
          });
          if (data?.rule) {
            const list = targetListForRule(data.rule);
            if (list) list.appendChild(buildRuleRow(data.rule));
            syncRuleGroups();
          }
          if (nameInput) nameInput.value = "";
          if (patternInput) patternInput.value = "";
          addMatcher.sync();
          nameInput?.focus();
          toast("Rule added");
        } catch (err) {
          showFormError(errorEl, err.message);
        } finally {
          if (submitBtn) {
            submitBtn.disabled = false;
            submitBtn.textContent = "Add rule";
          }
        }
      });
    }

    if (editForm) {
      const errorEl = qs("#edit-rule-error");
      editForm.addEventListener("submit", async (event) => {
        event.preventDefault();
        hideFormError(errorEl);
        const ruleId = qs("#edit-rule-id")?.value.trim() || "";
        if (!ruleId) return;
        const name = qs("#edit-rule-name")?.value.trim() || "";
        const feedId = qs("#edit-rule-feed-id")?.value.trim() || "";
        const action = qs("#edit-rule-action")?.value || "mute";
        const kind = qs("#edit-rule-matcher-kind")?.value || "keyword";
        const field = qs("#edit-rule-field")?.value || "any";
        const pattern = qs("#edit-rule-pattern")?.value.trim() || "";
        const threshold = Number(qs("#edit-rule-threshold")?.value || "0.75");
        const enabled = Boolean(qs("#edit-rule-enabled")?.checked);
        const matcher = buildMatcherPayload(kind, field, pattern, threshold);

        const saveBtn = qs("#btn-save-rule");
        if (saveBtn) {
          saveBtn.disabled = true;
          saveBtn.textContent = "Saving…";
        }
        try {
          const data = await api(`/api/triage/rules/${encodeURIComponent(ruleId)}`, {
            method: "PATCH",
            body: {
              name,
              feed_id: feedId || null,
              action,
              matcher,
              enabled,
            },
          });
          if (data?.rule) {
            const newRow = buildRuleRow(data.rule);
            const existingRow = qs(`.rule-row[data-rule-id="${CSS.escape(ruleId)}"]`);
            const targetList = targetListForRule(data.rule);
            if (existingRow && targetList) {
              if (existingRow.parentElement === targetList) {
                existingRow.replaceWith(newRow);
              } else {
                existingRow.remove();
                targetList.appendChild(newRow);
              }
            } else if (targetList) {
              targetList.appendChild(newRow);
            }
            syncRuleGroups();
          }
          closeModals();
          toast("Rule updated");
        } catch (err) {
          showFormError(errorEl, err.message);
        } finally {
          if (saveBtn) {
            saveBtn.disabled = false;
            saveBtn.textContent = "Save changes";
          }
        }
      });
    }

    if (reapplyBtn) {
      reapplyBtn.addEventListener("click", async () => {
        const prevText = reapplyBtn.textContent;
        reapplyBtn.disabled = true;
        reapplyBtn.textContent = "Applying…";
        try {
          const data = await api("/api/triage/reapply", { method: "POST" });
          applyCounts(data?.counts);
          const stats = data?.stats || {};
          const evaluated = stats.evaluated ?? 0;
          const highlighted = stats.highlighted ?? 0;
          const muted = stats.muted ?? 0;
          toast(
            `Evaluated ${evaluated} entries: ${highlighted} highlighted, ${muted} muted`
          );
        } catch (err) {
          toast(err.message, { type: "error" });
        } finally {
          reapplyBtn.disabled = false;
          reapplyBtn.textContent = prevText || "Apply rules to recent entries";
        }
      });
    }

    const main = qs("#main-content");
    if (main) {
      main.addEventListener("click", async (event) => {
        const editBtn = closestEl(event.target, "[data-edit-rule-id]");
        if (editBtn) {
          const row = editBtn.closest(".rule-row");
          if (row) openEditRuleModal(row);
          return;
        }

        const toggleBtn = closestEl(event.target, "[data-toggle-rule-id]");
        if (toggleBtn) {
          const ruleId = toggleBtn.dataset.toggleRuleId || "";
          const currentlyEnabled = toggleBtn.dataset.ruleEnabled === "true";
          if (!ruleId) return;
          toggleBtn.disabled = true;
          try {
            const data = await api(`/api/triage/rules/${encodeURIComponent(ruleId)}`, {
              method: "PATCH",
              body: { enabled: !currentlyEnabled },
            });
            const row = toggleBtn.closest(".rule-row");
            if (row && data?.rule) {
              row.replaceWith(buildRuleRow(data.rule));
            }
            toast(data?.rule?.enabled ? "Rule enabled" : "Rule disabled");
          } catch (err) {
            toggleBtn.disabled = false;
            toast(err.message, { type: "error" });
          }
          return;
        }

        const deleteBtn = closestEl(event.target, "[data-delete-rule-id]");
        if (deleteBtn) {
          const ruleId = deleteBtn.dataset.deleteRuleId || "";
          if (!ruleId) return;
          deleteBtn.disabled = true;
          try {
            await api(`/api/triage/rules/${encodeURIComponent(ruleId)}`, {
              method: "DELETE",
            });
            const row = deleteBtn.closest(".rule-row");
            if (row) row.remove();
            syncRuleGroups();
            toast("Rule deleted");
          } catch (err) {
            deleteBtn.disabled = false;
            toast(err.message, { type: "error" });
          }
        }
      });
    }
  }

  /* Admin Dashboard Actions */
  function initAdminActions() {
    const main = qs("#main-content");
    if (!main) return;

    main.addEventListener("click", (event) => {
      const purgeBtn = closestEl(event.target, "[data-admin-purge-feed]");
      if (purgeBtn) {
        event.preventDefault();
        const username = purgeBtn.dataset.adminUsername || "";
        const feedId = purgeBtn.dataset.adminPurgeFeed || "";
        const title = purgeBtn.dataset.feedTitle || "this feed";
        if (!username || !feedId) return;
        openConfirmModal({
          title: `Delete "${title}"?`,
          message: `Permanently delete "${title}" and all of its entries and search hits for ${username}? This cannot be undone.`,
          confirmLabel: "Delete feed & entries",
          onConfirm: async () => {
            const res = await api(
              `/api/admin/users/${encodeURIComponent(username)}/feeds/${encodeURIComponent(feedId)}`,
              { method: "DELETE" }
            );
            const removed = res?.entries_removed ?? 0;
            toast(`Deleted "${title}" (${removed} ${removed === 1 ? "entry" : "entries"} removed)`);
            window.location.reload();
          },
        });
        return;
      }

      const clearBtn = closestEl(event.target, "[data-admin-clear-entries]");
      if (clearBtn) {
        event.preventDefault();
        const username = clearBtn.dataset.adminClearEntries || "";
        if (!username) return;
        openConfirmModal({
          title: `Clear all entries for "${username}"?`,
          message: `Permanently remove all stored entries and search hits for ${username}? Subscriptions and folders will be kept.`,
          confirmLabel: "Clear all entries",
          onConfirm: async () => {
            const res = await api(
              `/api/admin/users/${encodeURIComponent(username)}/entries`,
              { method: "DELETE" }
            );
            const removed = res?.entries_removed ?? 0;
            toast(`Cleared ${removed} ${removed === 1 ? "entry" : "entries"} for ${username}`);
            window.location.reload();
          },
        });
        return;
      }

      const deleteBtn = closestEl(event.target, "[data-admin-delete-user]");
      if (deleteBtn) {
        event.preventDefault();
        const username = deleteBtn.dataset.adminDeleteUser || "";
        if (!username) return;
        openConfirmModal({
          title: `Delete user "${username}"?`,
          message: `Permanently delete all feeds, entries, folders, search indexes, and disk data for ${username}? This cannot be undone.`,
          confirmLabel: "Delete user",
          onConfirm: async () => {
            await api(`/api/admin/users/${encodeURIComponent(username)}`, {
              method: "DELETE",
            });
            toast(`Deleted user "${username}"`);
            if (window.location.pathname.startsWith("/admin/users/")) {
              window.location.assign("/admin");
            } else {
              window.location.reload();
            }
          },
        });
      }
    });
  }

  applySidebarInitialState();
  initButtons();
  initReusableModals();
  initSettingsForm();
  initSubscribeFlow();
  initFolderAndFeedControls();
  initSidebarDragDrop();
  initSidebarContextMenu();
  initUnreadCountClickToMarkRead();
  initAdminActions();
  initTriageControls();
  initDelegatedInteractions();
  initScrollTracking();
  initInfiniteScroll();
  initRefreshStatusPolling();
})();
