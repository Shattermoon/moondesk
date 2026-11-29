(() => {
  if (window.MOONDESK_CHATGPT_DOM) return;

  const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
  const visible = (node) => Boolean(
    node &&
    node.isConnected &&
    !node.closest('[hidden],[aria-hidden="true"],[inert]') &&
    node.getClientRects().length > 0
  );
  const compact = (value) => String(value || '').replace(/\s+/g, ' ').trim();
  const normalizeModel = (value) => String(value || '').toLowerCase().replace(/[^a-z0-9.]/g, '');
  const PROVIDER_EFFORTS = new Set(['none', 'minimal', 'low', 'medium', 'high', 'xhigh', 'max', 'ultra', 'pro']);

  const projectIdFromPath = (pathname = location.pathname) => {
    const match = /^\/g\/(g-p-[0-9a-f]{32})(?:-[^/]+)?(?:\/|$)/i.exec(pathname);
    return match?.[1]?.toLowerCase() || null;
  };

  const conversationIdFromPath = (pathname = location.pathname) => {
    const match = /\/c\/([0-9a-f-]{16,64})(?:\/|$)/i.exec(pathname);
    return match?.[1] || null;
  };

  const LEGACY_TURN = 'section[data-testid^="conversation-turn"]';
  const SHELL_TURN = '[data-app-shell-main-surface] [data-thread-find-target="conversation"] [data-turn-key]';
  const SEARCH_TURN = '[data-chatgpt-search-unit-key]';
  const TURN = `${LEGACY_TURN}, ${SHELL_TURN}, ${SEARCH_TURN}`;
  const PICKER = '[data-testid="composer-intelligence-picker-content"], [data-model-picker-view]';

  function onKeptPage(node) {
    for (let page = node?.closest?.('[data-app-shell-page-surface]'); page;
      page = page.parentElement?.closest?.('[data-app-shell-page-surface]')) {
      if (getComputedStyle(page).display === 'none') return true;
    }
    return false;
  }

  function composerCssVisible(node) {
    try {
      if (!node || onKeptPage(node)) return false;
      for (let parent = node; parent; parent = parent.parentElement) {
        const style = getComputedStyle(parent);
        if (style.display === 'none' || style.visibility === 'hidden' || style.visibility === 'collapse') return false;
      }
      return true;
    } catch {
      return false;
    }
  }

  function composer() {
    const classic = [...document.querySelectorAll('#prompt-textarea')].filter(composerCssVisible);
    if (classic.length) return classic.length === 1 ? classic[0] : null;
    const candidates = [...document.querySelectorAll(
      'form[data-chatgpt-composer] [contenteditable="true"][role="textbox"], ' +
      'form [data-composer-markdown][contenteditable="true"][role="textbox"]'
    )].filter((node) =>
      !node.closest(`${TURN},.markdown,[hidden],[aria-hidden="true"],[inert]`) && composerCssVisible(node)
    );
    return candidates.length === 1 ? candidates[0] : null;
  }

  const composerForm = () => composer()?.closest('form') || null;
  const composerWritable = () => {
    const box = composer();
    return Boolean(
      box?.isConnected &&
      box.getAttribute('aria-disabled') !== 'true' &&
      box.getAttribute('contenteditable') !== 'false'
    );
  };
  const composerSubmitReady = () => Boolean(
    composerWritable() && !generating() && !composerText().trim()
  );

  function renderedComposerNode(node) {
    if (!node?.isConnected || node.closest(`${TURN},[data-message-author-role],[hidden],[aria-hidden="true"],[inert]`)) {
      return false;
    }
    for (let parent = node; parent; parent = parent.parentElement) {
      const style = getComputedStyle(parent);
      if (style.display === 'none' || style.visibility === 'hidden' || style.visibility === 'collapse') return false;
    }
    return true;
  }

  function nativeComposerControls(selector) {
    const form = composerForm();
    return [...(form || document).querySelectorAll(selector)].filter((button) =>
      renderedComposerNode(button) && (!form || button.closest('form') === form)
    );
  }

  const STOP_SQUARE = /^\s*M4\.5 5\.75/;
  function primarySlotControls() {
    const form = composerForm();
    if (!form) return [];
    return [...form.querySelectorAll('button[class*="size-token-button-composer"][class*="bg-composer-primary"]')]
      .filter((button) => renderedComposerNode(button) && button.closest('form') === form);
  }

  function isStopSquare(button) {
    if (!button || button.hasAttribute('data-state')) return false;
    const paths = button.querySelectorAll('svg path');
    return paths.length === 1 && STOP_SQUARE.test(paths[0].getAttribute('d') || '');
  }

  function stopControls() {
    const labelled = nativeComposerControls(
      'button[data-testid="stop-button"],button[data-testid="composer-stop-button"],' +
      'button[aria-label="Stop streaming"],button[aria-label="Stop generating"],button[aria-label="Stop answering"]'
    );
    return labelled.length ? labelled : primarySlotControls().filter(isStopSquare);
  }

  function generating() {
    if (stopControls().length) return true;
    return false;
  }

  async function stopGeneration(timeoutMs = 10000, stillCurrent = () => true) {
    if (!stillCurrent()) return false;
    if (!generating()) return true;
    const controls = stopControls();
    if (controls.length !== 1) return false;
    const stop = controls[0];
    if (stop.disabled || stop.getAttribute('aria-disabled') === 'true') return false;
    stop.click();
    return Boolean(await waitFor(() => {
      if (!stillCurrent()) return null;
      return !generating() ? true : null;
    }, timeoutMs));
  }

  function localeFreeSendControls() {
    const box = composer();
    const form = box?.closest('form');
    if (!form) return [];
    const drafted = (typeof box.innerText === 'string' ? box.innerText : box.textContent || '').trim();
    if (!drafted || generating()) return [];
    return primarySlotControls().filter((button) => {
      if (button.hasAttribute('data-state')) return false;
      const paths = button.querySelectorAll('svg path');
      if (paths.length === 1 && STOP_SQUARE.test(paths[0].getAttribute('d') || '')) return false;
      return paths.length >= 1 && paths.length <= 2;
    });
  }

  function sendButton() {
    const labelled = nativeComposerControls(
      'button[data-testid="send-button"],button[data-testid="composer-submit-button"],' +
      'form button[aria-label^="Send" i],form[data-chatgpt-composer] button[type="submit"]'
    );
    const buttons = labelled.length ? labelled : localeFreeSendControls();
    return buttons.length === 1 ? buttons[0] : null;
  }

  async function waitFor(read, timeoutMs = 12000, intervalMs = 80) {
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
      try {
        const value = await read();
        if (value) return value;
      } catch {}
      await sleep(intervalMs);
    }
    return null;
  }

  function projectHomeUrl() {
    const projectId = projectIdFromPath();
    if (!projectId) return null;
    const match = /^\/g\/([^/]+)/i.exec(location.pathname);
    if (!match) return null;
    return location.origin + '/g/' + match[1] + '/project';
  }

  function waitForComposerReady(timeoutMs = 15000, stillCurrent = () => true) {
    if (!stillCurrent()) return Promise.resolve(false);
    if (composerWritable() && !generating()) return Promise.resolve(true);
    return new Promise((resolve) => {
      let done = false;
      const finish = (value) => {
        if (done) return;
        done = true;
        observer.disconnect();
        clearTimeout(timer);
        resolve(value);
      };
      const check = () => {
        if (!stillCurrent()) return finish(false);
        if (composerWritable() && !generating()) finish(true);
      };
      const observer = new MutationObserver(check);
      observer.observe(document.documentElement, {
        childList: true,
        subtree: true,
        attributes: true,
        attributeFilter: [
          'class', 'style', 'hidden', 'aria-hidden', 'inert', 'contenteditable', 'aria-disabled',
          'data-chatgpt-composer', 'data-composer-markdown'
        ]
      });
      const timer = setTimeout(() => finish(false), timeoutMs);
      check();
    });
  }

  function messageNodes(role) {
    const selectors = [
      `[data-message-author-role="${role}"]`,
      `[data-content-search-unit-key$=":${role}"]`,
      `[data-chatgpt-search-unit-key$=":${role}"]`,
      role === 'assistant' ? '[data-chatgpt-agent-turn-start]' : null
    ].filter(Boolean).join(',');
    const found = [...document.querySelectorAll(selectors)].filter((node) =>
      !onKeptPage(node) && composerCssVisible(node)
    );
    return [...new Set(found)];
  }

  const userMessages = () => messageNodes('user');
  const assistantMessages = () => messageNodes('assistant');

  const taskMarkerPresent = (marker) => userMessages().some(
    (node) => (node.innerText || node.textContent || '').includes(marker)
  );

  function modelPickerTrigger() {
    const root = composerForm();
    if (!root) return null;
    const reported = '[data-codex-intelligence-trigger],[data-composer-navigation-target="reasoning"]';
    const candidates = [...new Set([
      ...root.querySelectorAll('button[aria-haspopup="menu"]'),
      ...document.querySelectorAll(reported)
    ])].filter(
      (node) =>
        node.matches?.('button,[role="button"]') &&
        visible(node) &&
        !node.closest(`${TURN},[data-message-author-role],.markdown,[contenteditable]`) &&
        node.id !== 'composer-plus-btn' &&
        node.getAttribute('data-testid') !== 'composer-plus-btn'
    );
    const owned = candidates.filter((node) =>
      node.getAttribute('data-moondesk-picker-route') === location.pathname
    );
    if (owned.length === 1) return owned[0];
    // Legacy provider pickers without the new reported anchors may still be uniquely identifiable.
    return candidates.length === 1 && !candidates[0].matches(reported) ? candidates[0] : null;
  }

  const pickerRoot = () => document.querySelector(PICKER);

  function providerEfforts(reasoningEffort) {
    return ({
      instant: ['none'],
      minimal: ['minimal'],
      low: ['low'],
      medium: ['medium'],
      high: ['high'],
      // Legacy saved Extra High profiles remain valid across the provider's xhigh -> max migration.
      extra_high: ['xhigh', 'max'],
      max: ['max'],
      ultra: ['ultra'],
      pro: ['pro']
    })[reasoningEffort] || [];
  }

  function resolveWantedEffort(desiredEfforts, offeredEfforts) {
    const offered = new Set(offeredEfforts.filter((effort) => PROVIDER_EFFORTS.has(effort)));
    return desiredEfforts.find((effort) => offered.has(effort)) || null;
  }


  function validPickerState(state) {
    const groupId = (value) =>
      typeof value === 'string' &&
      /^[\p{L}\p{N}._: -]{1,80}$/u.test(value) &&
      value.trim() === value &&
      value.trim();
    if (!state || typeof state !== 'object') return null;

    if (state.selected) {
      const selected = state.selected;
      return (
        typeof selected.id === 'string' &&
        /^[a-zA-Z0-9._-]{1,80}$/.test(selected.id) &&
        PROVIDER_EFFORTS.has(selected.effort)
      ) ? { selected: { id: selected.id, effort: selected.effort } } : null;
    }

    if (
      typeof state.version !== 'string' ||
      !Number.isInteger(state.currentBucket) ||
      !Array.isArray(state.versions) ||
      state.versions.length < 1 ||
      state.versions.length > 20 ||
      !Array.isArray(state.choices) ||
      state.choices.length < 1 ||
      state.choices.length > 12
    ) {
      return null;
    }
    if (
      !state.versions.every((version) =>
        groupId(version.id) &&
        typeof version.label === 'string' &&
        version.label.trim().length > 0 &&
        version.label.length <= 80
      ) ||
      !state.choices.every((choice) =>
        Number.isInteger(choice.bucket) &&
        typeof choice.id === 'string' &&
        /^[a-zA-Z0-9._-]{1,80}$/.test(choice.id) &&
        typeof choice.label === 'string' &&
        choice.label.length > 0 &&
        choice.label.length <= 80 &&
        groupId(choice.familyId) &&
        typeof choice.familyLabel === 'string' &&
        choice.familyLabel.length > 0 &&
        choice.familyLabel.length <= 80 &&
        PROVIDER_EFFORTS.has(choice.effort) &&
        typeof choice.available === 'boolean'
      ) ||
      new Set(state.versions.map((version) => version.id)).size !== state.versions.length ||
      new Set(state.choices.map((choice) => choice.bucket)).size !== state.choices.length ||
      !state.versions.some((version) => version.id === state.version) ||
      !state.choices.some((choice) => choice.bucket === state.currentBucket)
    ) {
      return null;
    }
    if (state.partial !== undefined && state.partial !== true) return null;
    if (state.partial && (!Array.isArray(state.nativeBuckets) || state.nativeBuckets.length > 12 ||
        state.nativeBuckets.some((bucket) => !Number.isInteger(bucket)) ||
        new Set(state.nativeBuckets).size !== state.nativeBuckets.length ||
        state.choices.some((choice) => !state.nativeBuckets.includes(choice.bucket)))) return null;
    return state;
  }

  function readPickerState() {
    return new Promise((resolve) => {
      const nonce = crypto.randomUUID();
      let done = false;
      const finish = (value) => {
        if (done) return;
        done = true;
        clearTimeout(timer);
        window.removeEventListener('message', receive);
        resolve(value);
      };
      const receive = (event) => {
        const data = event.data;
        if (
          event.source !== window ||
          event.origin !== location.origin ||
          data?.source !== 'moondesk-picker-reply' ||
          data.nonce !== nonce ||
          data.v !== 1
        ) {
          return;
        }
        finish(validPickerState(data.picker));
      };
      const timer = setTimeout(() => finish(null), 1500);
      window.addEventListener('message', receive);
      window.postMessage({ source: 'moondesk-picker-ask', nonce, v: 1 }, location.origin);
    });
  }

  function readCorrelationEvidence() {
    return new Promise((resolve) => {
      const nonce = crypto.randomUUID();
      let done = false;
      const finish = (value) => {
        if (done) return;
        done = true;
        clearTimeout(timer);
        window.removeEventListener('message', receive);
        resolve(value);
      };
      const receive = (event) => {
        const data = event.data;
        if (
          event.source !== window ||
          event.origin !== location.origin ||
          data?.source !== 'moondesk-correlation-reply' ||
          data.nonce !== nonce ||
          data.v !== 1
        ) {
          return;
        }
        const value = data.correlation;
        const routeConversation = conversationIdFromPath();
        if (
          !value ||
          !routeConversation ||
          value.conversationId !== routeConversation ||
          !Array.isArray(value.requestIds) ||
          value.requestIds.length < 1 ||
          value.requestIds.length > 32 ||
          value.requestIds.some(
            (requestId) => typeof requestId !== 'string' || !/^[a-z0-9_-]{1,100}$/i.test(requestId)
          )
        ) {
          finish(null);
          return;
        }
        finish({
          conversationId: routeConversation,
          requestIds: [...new Set(value.requestIds)]
        });
      };
      const timer = setTimeout(() => finish(null), 1200);
      window.addEventListener('message', receive);
      window.postMessage({ source: 'moondesk-correlation-ask', nonce, v: 1 }, location.origin);
    });
  }

  async function prepareChatModelSurface(stillCurrent = () => true) {
    const radios = () => [...document.querySelectorAll('[role="radio"][data-tpp-toggle-value]')].filter(visible);
    const state = () => {
      const nodes = radios();
      const chat = nodes.filter((node) => node.getAttribute('data-tpp-toggle-value') === 'chatgpt');
      const work = nodes.filter((node) => node.getAttribute('data-tpp-toggle-value') === 'work');
      return chat.length === 1 && work.length === 1 ? { chat: chat[0], work: work[0] } : null;
    };

    if (!stillCurrent()) return false;
    const before = state();
    if (!before) return radios().length === 0 && stillCurrent();
    if (before.chat.getAttribute('aria-checked') === 'true') return true;
    if (
      before.work.getAttribute('aria-checked') !== 'true' ||
      before.chat.disabled ||
      before.chat.getAttribute('aria-disabled') === 'true'
    ) {
      return false;
    }
    return new Promise((resolve) => {
      let done = false;
      const finish = (value) => {
        if (done) return;
        done = true;
        observer.disconnect();
        clearTimeout(timer);
        resolve(value);
      };
      const check = () => {
        if (!stillCurrent()) return finish(false);
        const next = state();
        if (
          next?.chat.getAttribute('aria-checked') === 'true' &&
          next.work.getAttribute('aria-checked') === 'false'
        ) finish(true);
      };
      const observer = new MutationObserver(check);
      observer.observe(document.documentElement, { subtree: true, childList: true, attributes: true });
      const timer = setTimeout(() => finish(false), 5000);
      before.chat.click();
      check();
    });
  }

  function pickerVersionNamed(row, expected) {
    const text = (node) => compact(node?.textContent);
    const name = compact(expected);
    for (let node = row, depth = 0; node && depth < 8; depth += 1) {
      if (text(node) === name) return true;
      node = [...(node.childNodes || [])].find((child) =>
        text(child) &&
        (child.nodeType === Node.TEXT_NODE ||
          (child.nodeType === Node.ELEMENT_NODE && !child.matches?.('svg,[hidden],[aria-hidden="true"],[inert]')))
      );
    }
    return false;
  }

  function modelPickerAccess(stillCurrent = () => true) {
    let motion = null;
    let openingRefusal = null;
    const shown = (node) => visible(node);
    const openPicker = () => {
      const panel = pickerRoot();
      return panel && panel.closest('[role="menu"],[role="dialog"]')?.getAttribute('data-state') !== 'closed'
        ? panel
        : null;
    };
    const wait = (read, timeoutMs = 3500) => new Promise((resolve) => {
      let reading = false;
      let dirty = false;
      let done = false;
      const finish = (value) => {
        if (done) return;
        done = true;
        observer.disconnect();
        clearTimeout(timer);
        clearInterval(poller);
        resolve(value);
      };
      const check = async () => {
        if (done) return;
        if (!stillCurrent()) return finish(null);
        if (reading) {
          dirty = true;
          return;
        }
        reading = true;
        try {
          let value = read();
          if (value?.then) value = await value;
          if (stillCurrent() && value) finish(value);
        } catch {
          finish(null);
        } finally {
          reading = false;
          if (dirty && !done) {
            dirty = false;
            void check();
          }
        }
      };
      const observer = new MutationObserver(check);
      observer.observe(document.documentElement, {
        subtree: true,
        childList: true,
        attributes: true,
        characterData: true
      });
      const poller = setInterval(check, 250);
      const timer = setTimeout(() => finish(null), timeoutMs);
      void check();
    });
    const state = (predicate = null, timeoutMs = 3500) => wait(async () => {
      const value = await readPickerState();
      if (!value || value.selected) return null;
      return !predicate || predicate(value) ? value : null;
    }, timeoutMs);
    const readyTrigger = () => wait(async () => {
      await readPickerState();
      return modelPickerTrigger();
    }, 15000);

    const key = (node, value) => {
      if (!node || !stillCurrent() || !visible(node)) return false;
      node.focus();
      node.dispatchEvent(new KeyboardEvent('keydown', {
        key: value,
        code: value,
        bubbles: true,
        cancelable: true
      }));
      return true;
    };

    return {
      state,
      openingRefusal: () => openingRefusal,
      async open() {
        openingRefusal = null;
        if (!stillCurrent()) return null;
        motion = document.createElement('style');
        motion.textContent =
          '[role="menu"]:has(> [data-testid="composer-intelligence-picker-content"]),' +
          '[role="dialog"]:has([data-testid="composer-intelligence-picker-content"]),' +
          '[role="menu"]:has([data-model-picker-view]),[role="menu"][data-model-picker-view]{animation:none!important}';
        document.head.append(motion);
        const trigger = await readyTrigger();
        if (!trigger || !(await prepareChatModelSurface(stillCurrent))) return null;
        if (!openPicker()) {
          const current = await readyTrigger();
          const before = await readPickerState();
          const nativeBefore = current?.getAttribute('data-selected-reasoning-effort');
          if (!key(current, 'Enter')) return null;
          if (!await wait(openPicker, 1500)) {
            if (!stillCurrent()) return null;
            const retry = await readyTrigger();
            const after = await readPickerState();
            const selected = (value) => value?.selected ||
              value?.choices?.find((choice) => choice.bucket === value.currentBucket);
            const a = selected(before), b = selected(after);
            if (!retry || !stillCurrent()) return null;
            if ((a && b && (a.id !== b.id || a.effort !== b.effort)) ||
                nativeBefore !== retry.getAttribute('data-selected-reasoning-effort')) {
              openingRefusal = 'changed';
              return null;
            }
            // A fallback click is safe only with unchanged, readable selection and the exact
            // still-owned trigger. Missing evidence is not permission to toggle a second time.
            if (!a || !b || a.id !== b.id || a.effort !== b.effort ||
                retry !== modelPickerTrigger() || !visible(retry)) return null;
            if (!openPicker()) retry.click();
            if (!await wait(openPicker, 1500)) return null;
          }
        }
        return state();
      },
      async close() {
        try {
          if (!stillCurrent()) return false;
          const panel = pickerRoot();
          if (!panel) return true;
          const dialog = panel.closest('[role="dialog"]');
          const active = document.activeElement;
          if (!shown(panel) && !shown(dialog)) return true;
          const target = panel.contains(active) || dialog?.contains(active) ? active : panel;
          if (!key(target, 'Escape')) return false;
          const closed = Boolean(await wait(() =>
            !shown(pickerRoot()) && (!dialog?.isConnected || !shown(dialog))
          ));
          if (closed && stillCurrent()) await readPickerState();
          return closed && stillCurrent();
        } finally {
          motion?.remove();
          motion = null;
        }
      },
      async version(versionId, homeVersion = null) {
        const before = await state();
        if (!before) return null;
        const versionRows = () => [...(pickerRoot()?.querySelectorAll('[role="menuitemradio"]') || [])].filter(visible);
        if (before.version === versionId && !versionRows().length) return before;
        const versionLabel = before.versions.find((version) => version.id === versionId)?.label;
        if (!versionLabel) return null;

        const listWasOpen = versionRows().length > 0;
        if (!listWasOpen) {
          // ChatGPT can remount the picker between awaited state reads. Reacquire the current
          // picker root instead of dereferencing a stale or temporarily-missing panel.
          const toggle = await wait(() => {
            const panel = pickerRoot();
            if (!panel) return null;
            const toggles = [...panel.querySelectorAll(
              '[role="menuitem"][aria-expanded], [role="menuitem"][data-model-picker-view-toggle]'
            )].filter(visible);
            return toggles.length === 1 ? toggles[0] : null;
          }, 3500);
          if (!toggle || !stillCurrent() || !visible(toggle)) return null;
          toggle.click();
        }
        const homeLabel = homeVersion && homeVersion !== versionId
          ? before.versions.find((version) => version.id === homeVersion)?.label
          : null;
        if (homeVersion && homeVersion !== versionId && !homeLabel) return null;
        const option = await wait(() => {
          const enabledRows = versionRows().filter((node) => node.getAttribute('aria-disabled') !== 'true');
          const rows = enabledRows.filter((node) => pickerVersionNamed(node, versionLabel));
          const back = homeLabel ? enabledRows.filter((node) => pickerVersionNamed(node, homeLabel)) : [];
          return rows.length === 1 && (!homeLabel || back.length === 1) ? rows[0] : null;
        }, listWasOpen ? 600 : 3500);
        if (!key(option, 'Enter')) return null;
        return state((next) => next.version === versionId && !versionRows().length);
      },
      async bucket(bucket) {
        let current = await state();
        for (let count = 0; current && count < 12; count += 1) {
          if (current.currentBucket === bucket) return current;
          const order = current.nativeBuckets || current.choices.map((choice) => choice.bucket);
          const from = order.indexOf(current.currentBucket);
          const to = order.indexOf(bucket);
          if (from < 0 || to < 0) return null;
          const expected = order[from + (to > from ? 1 : -1)];
          // Do not step onto an unreadable lane; we could not prove its state or restore safely.
          if (!current.choices.some((choice) => choice.bucket === expected)) return null;
          const control = await wait(() => {
            const panel = pickerRoot();
            if (!panel) return null;
            const controls = [...panel.querySelectorAll('[role="menuitem"][aria-keyshortcuts]')].filter(
              (node) => visible(node) && (node.getAttribute('aria-keyshortcuts') || '').includes('ArrowRight')
            );
            return controls.length === 1 ? controls[0] : null;
          }, 3500);
          if (!control || !key(control, to > from ? 'ArrowRight' : 'ArrowLeft')) {
            return null;
          }
          const version = current.version;
          current = await state(
            (next) => next.version === version && next.currentBucket === expected,
            3500
          );
        }
        return null;
      }
    };
  }

  function legacyDisplayFamilyMatches(choice, profile) {
    const requested = [profile?.modelKey, profile?.modelLabel]
      .filter((value) => typeof value === 'string' && value.trim())
      .map(normalizeModel);
    // GPT-5.6 Sol is the product/display family. ChatGPT's live picker uses execution ids
    // `gpt-5-6` (Instant) and `gpt-5-6-thinking` (reasoning); `gpt-5-6-pro` is a different
    // family and must never be admitted by this compatibility rule. This mirrors CoS's
    // account-observed stale-default resolution without turning arbitrary labels into aliases.
    const wantsGpt56Sol = requested.some((value) =>
      value === 'gpt5.6sol' || value === '5.6sol' || value === 'sol'
    );
    if (!wantsGpt56Sol) return false;
    const executionId = String(choice?.id || '').trim().toLowerCase();
    return executionId === 'gpt-5-6' || executionId === 'gpt-5-6-thinking';
  }

  function modelRank(choice, profile) {
    const requested = [profile?.modelKey, profile?.modelLabel].filter(
      (value) => typeof value === 'string' && value.trim()
    );
    if (requested.some((model) => choice.familyId === model || choice.id === model)) return 2;
    if (requested.some((model) =>
      normalizeModel(choice.familyLabel) === normalizeModel(model) ||
      normalizeModel(choice.label) === normalizeModel(model)
    )) return 1;
    return legacyDisplayFamilyMatches(choice, profile) ? 1 : 0;
  }

  function modelMatches(choice, profile) {
    return modelRank(choice, profile) > 0;
  }

  function choiceMatchesResolvedProfile(state, choice, profile) {
    if (!choice?.available || !modelMatches(choice, profile)) return false;
    const desired = providerEfforts(profile?.reasoningEffort);
    if (!desired.length) return false;
    const modelChoices = state.choices.filter((entry) => entry.available && modelRank(entry, profile) > 0);
    const bestRank = Math.max(0, ...modelChoices.map((entry) => modelRank(entry, profile)));
    const offered = modelChoices.filter((entry) => modelRank(entry, profile) === bestRank);
    if (!offered.length || new Set(offered.map((entry) => entry.familyId)).size !== 1) return false;
    const wanted = resolveWantedEffort(desired, offered.map((entry) => entry.effort));
    return Boolean(
      wanted &&
      modelRank(choice, profile) === bestRank &&
      choice.familyId === offered[0].familyId &&
      choice.effort === wanted
    );
  }

  function visibleModelSelection(profile = null) {
    const node = pickerRoot() || modelPickerTrigger();
    if (node?.getAttribute('data-moondesk-selected-route') !== location.pathname) return null;
    const model = node.getAttribute('data-moondesk-selected-model');
    const reasoningEffort = node.getAttribute('data-moondesk-selected-effort');
    if (
      typeof model !== 'string' ||
      !/^[a-zA-Z0-9._-]{1,80}$/.test(model) ||
      !PROVIDER_EFFORTS.has(reasoningEffort)
    ) return null;
    if (profile) {
      const desired = providerEfforts(profile.reasoningEffort);
      const requested = [profile.modelKey, profile.modelLabel].filter(Boolean);
      if (!desired.includes(reasoningEffort) || !requested.some((value) => value === model)) return null;
    }
    return { model, reasoningEffort };
  }

  function selectionFromPickerSnapshot(snapshot, profile) {
    if (snapshot && !snapshot.selected) {
      const choice = snapshot.choices?.find((entry) => entry.bucket === snapshot.currentBucket);
      return choiceMatchesResolvedProfile(snapshot, choice, profile)
        ? { model: choice.id, reasoningEffort: choice.effort }
        : null;
    }
    if (snapshot?.selected) {
      const expectedEfforts = providerEfforts(profile?.reasoningEffort);
      const requested = [profile?.modelKey, profile?.modelLabel].filter(Boolean);
      const modelConfirmed = requested.some((value) => snapshot.selected.id === value);
      if (modelConfirmed && expectedEfforts.includes(snapshot.selected.effort)) {
        return { model: snapshot.selected.id, reasoningEffort: snapshot.selected.effort };
      }
    }
    return null;
  }

  async function selectedModelAndEffortWithoutPicker(profile) {
    return selectionFromPickerSnapshot(await readPickerState(), profile);
  }

  async function selectedModelAndEffort(profile) {
    const snapshot = await readPickerState();
    const confirmedWithoutPicker = selectionFromPickerSnapshot(snapshot, profile);
    if (snapshot && !snapshot.selected) return confirmedWithoutPicker;
    if (confirmedWithoutPicker) return confirmedWithoutPicker;

    const fromFullState = (state) => {
      const choice = state?.choices?.find((entry) => entry.bucket === state.currentBucket);
      return choiceMatchesResolvedProfile(state, choice, profile)
        ? { model: choice.id, reasoningEffort: choice.effort }
        : null;
    };

    const ui = modelPickerAccess();
    const full = await ui.open();
    if (!full) {
      await ui.close();
      return null;
    }
    const confirmed = fromFullState(full);
    const closed = await ui.close();
    if (!closed || !confirmed) return null;
    const after = await selectedModelAndEffortWithoutPicker(profile);
    return after?.model === confirmed.model && after.reasoningEffort === confirmed.reasoningEffort ? after : null;
  }

  async function restoreModelPicker(ui, original) {
    const version = await ui.version(original.version);
    if (!version) return false;
    const state = await ui.bucket(original.currentBucket);
    const previous = original.choices.find((choice) => choice.bucket === original.currentBucket);
    const selected = state?.choices.find((choice) => choice.bucket === state.currentBucket);
    return Boolean(
      previous &&
      selected?.id === previous.id &&
      selected?.effort === previous.effort
    );
  }

  function collectModelChoices(result, state) {
    for (const choice of state.choices.filter((entry) => entry.available)) {
      const existing = result.get(choice.familyId) || {
        id: choice.familyId,
        label: choice.familyLabel,
        efforts: [],
        aliases: [],
        choices: []
      };
      if (!existing.efforts.includes(choice.effort)) existing.efforts.push(choice.effort);
      if (!existing.aliases.includes(choice.id)) existing.aliases.push(choice.id);
      if (!existing.choices.some((entry) => entry.id === choice.id && entry.effort === choice.effort)) {
        existing.choices.push({ id: choice.id, effort: choice.effort });
      }
      result.set(choice.familyId, existing);
    }
  }

  async function inspectModelSettings(stillCurrent = () => true, failure = () => {}) {
    const ui = modelPickerAccess(stillCurrent);
    const original = await ui.open();
    if (!original) {
      await ui.close();
      failure('picker_unavailable');
      return null;
    }

    const result = new Map();
    let restored = false;
    let closed = false;
    try {
      // Read each account-evaluated version once. The provider-owned choices already include
      // availability/denial state, so walking every effort as a separate mutation only makes
      // discovery slower and more fragile on the current shell.
      if (original.partial) throw new Error('version_unconfirmed');
      collectModelChoices(result, original);
      for (const version of original.versions.filter((entry) => entry.id !== original.version)) {
        if (!stillCurrent()) throw new Error('catalog_deadline');
        const state = await ui.version(version.id, original.version);
        // Do not publish a partial catalog as a complete account catalog.
        if (!state || state.partial) throw new Error('version_unconfirmed');
        collectModelChoices(result, state);
      }
    } catch (error) {
      failure(['catalog_deadline', 'version_unconfirmed'].includes(error?.message) ? error.message : 'model_unconfirmed');
      result.clear();
    } finally {
      if (stillCurrent()) restored = await restoreModelPicker(ui, original);
      closed = await ui.close();
    }

    if (!restored) failure('restore_failed');
    if (!closed) failure('picker_close_failed');
    return restored && closed && stillCurrent() && result.size ? [...result.values()] : null;
  }

  async function selectModelSettings(profile, failure = () => {}, stillCurrent = () => true, confirmFallback = () => {}) {
    let failureCode = null;
    let failureDetail = null;
    const fail = (code) => {
      if (!failureCode) failureCode = code;
      return false;
    };
    const publishFailure = () => {
      try { failure(failureCode || 'selection_unconfirmed', failureDetail); } catch {}
      return false;
    };

    const desiredEfforts = providerEfforts(profile?.reasoningEffort);
    if (!desiredEfforts.length) {
      fail('effort_invalid');
      return publishFailure();
    }
    if (!stillCurrent()) {
      fail('launch_target_changed');
      return publishFailure();
    }
    const alreadySelected = await selectedModelAndEffortWithoutPicker(profile);
    if (alreadySelected && stillCurrent()) return true;
    if (!stillCurrent()) {
      fail('launch_target_changed');
      return publishFailure();
    }
    const ui = modelPickerAccess(stillCurrent);
    const original = await ui.open();
    if (!original) {
      const changed = ui.openingRefusal?.() === 'changed';
      const closed = await ui.close();
      // Enter can move a native effort control without mounting a menu. Accept only
      // the exact requested pair after closure, never a second unproven interaction.
      if (changed && closed && stillCurrent() && await selectedModelAndEffortWithoutPicker(profile) && stillCurrent()) return true;
      fail(changed ? 'selection_changed_after_open' : 'picker_unavailable');
      return publishFailure();
    }

    let selected = false;
    let expectedChoice = null;
    let fallback = false;
    let closed = false;
    try {
      const current = original.choices.find((choice) => choice.bucket === original.currentBucket);
      if (
        current?.available &&
        modelRank(current, profile) === 2 &&
        desiredEfforts.includes(current.effort)
      ) {
        expectedChoice = current;
        selected = true;
      } else {
        const currentVersion = original.versions.find((version) => version.id === original.version);
        const versions = [currentVersion, ...original.versions.filter((version) => version.id !== original.version)].filter(Boolean);
        const offered = [];
        const unavailable = [];
        const skipped = [];
        const exactHere = original.choices.filter((choice) =>
          choice.available && modelRank(choice, profile) === 2 && desiredEfforts.includes(choice.effort)
        );
        // A unique exact pair on the opening version needs no unrelated version traversal.
        if (exactHere.length === 1) {
          offered.push({ version: original.version, choice: exactHere[0], rank: 2 });
        } else {
          for (const version of versions) {
            if (!stillCurrent()) { fail('launch_target_changed'); break; }
            const state = version.id === original.version ? original : await ui.version(version.id, original.version);
            if (!state) { skipped.push(version.id); continue; }
            if (state.partial) skipped.push(version.id);
            for (const choice of state.choices) {
              const rank = modelRank(choice, profile);
              if (rank && !choice.available) unavailable.push({ choice, rank });
              if (choice.available && rank) offered.push({ version: version.id, choice, rank });
            }
          }
        }
        if (!failureCode && !offered.length) fail(skipped.length ? 'version_unconfirmed' : 'model_unavailable');

        // Never satisfy a missing effort on an exact execution model by selecting a
        // different model that happens to share its display label.
        const bestRank = Math.max(0, ...offered.map((entry) => entry.rank), ...unavailable.map((entry) => entry.rank));
        const matching = offered.filter((entry) => entry.rank === bestRank);
        let wantedEffort = null;
        if (!failureCode) {
          wantedEffort = resolveWantedEffort(desiredEfforts, matching.map((entry) => entry.choice.effort));
          // An account with a lower entitlement can run the same execution model at High.
          // Only the explicitly supported Extra High -> High fallback is allowed; never infer
          // absence from an incomplete catalog, switch models, or fall back below High.
          if (!wantedEffort && !skipped.length && bestRank === 2 &&
              profile.reasoningEffort === 'extra_high' &&
              matching.some((entry) => entry.choice.id === profile.modelKey && entry.choice.effort === 'high')) {
            wantedEffort = 'high';
            fallback = true;
          }
          if (!wantedEffort) {
            failureDetail = {
              availableEfforts: [...new Set(matching.map((entry) => entry.choice.effort))],
              unavailableEfforts: [...new Set(unavailable.filter((entry) => entry.rank === bestRank).map((entry) => entry.choice.effort))]
            };
            fail(skipped.length ? 'version_unconfirmed' : 'effort_unavailable');
          }
        }

        let wanted = null;
        if (!failureCode) {
          const candidates = matching.filter((entry) => entry.choice.effort === wantedEffort &&
            (!fallback || entry.choice.id === profile.modelKey));
          const rank = Math.max(0, ...candidates.map((candidate) => candidate.rank));
          const matches = candidates.filter((candidate) => candidate.rank === rank);
          if (skipped.length && rank < 2) {
            fail('version_unconfirmed');
          } else if (
            !matches.length ||
            new Set(matches.map((candidate) => candidate.choice.familyId)).size !== 1 ||
            new Set(matches.map((candidate) => `${candidate.choice.id}\u0000${candidate.choice.effort}`)).size !== 1
          ) {
            fail('candidate_ambiguous');
          } else {
            wanted = matches.find((candidate) =>
              candidate.version === original.version && candidate.choice.bucket === original.currentBucket
            ) || matches[0];
          }
        }

        if (!failureCode && wanted) {
          const state = await ui.version(wanted.version, original.version);
          const choice = wanted.choice;
          if (!state?.choices.some((next) =>
            next.bucket === choice.bucket &&
            next.available &&
            next.id === choice.id &&
            next.effort === choice.effort
          )) {
            fail('choice_stale');
          } else {
            const after = await ui.bucket(choice.bucket);
            if (!after) {
              fail('bucket_unconfirmed');
            } else {
              const confirmed = after.choices.find((entry) => entry.bucket === after.currentBucket);
              selected = Boolean(
                confirmed?.available === true &&
                confirmed.id === choice.id &&
                confirmed.effort === choice.effort &&
                modelRank(confirmed, profile) > 0
              );
              if (selected) expectedChoice = choice;
              else fail('selection_unconfirmed');
            }
          }
        }
      }
    } finally {
      if (!selected && stillCurrent()) {
        const restoredVersion = await ui.version(original.version);
        const restored = restoredVersion ? await ui.bucket(original.currentBucket) : null;
        if (!restored && !failureCode) fail('restore_failed');
      }
      closed = await ui.close();
    }

    if (!selected) return publishFailure();
    if (!closed) {
      fail('picker_close_failed');
      return publishFailure();
    }
    const resolvedProfile = fallback
      ? { modelKey: expectedChoice.id, reasoningEffort: 'high' }
      : profile;
    const afterClose = await selectedModelAndEffortWithoutPicker(resolvedProfile);
    if (!stillCurrent() || !afterClose || afterClose.model !== expectedChoice?.id ||
        afterClose.reasoningEffort !== expectedChoice?.effort) {
      fail(stillCurrent() ? 'selection_changed_after_close' : 'launch_target_changed');
      return publishFailure();
    }
    if (fallback) confirmFallback({ model: afterClose.model, reasoningEffort: afterClose.reasoningEffort });
    return true;
  }

  function composerText(box = composer()) {
    if (!box) return '';
    return typeof box.innerText === 'string' ? box.innerText.trim() : (box.textContent || '').trim();
  }

  // Read authored line breaks independently of background-tab layout.
  function authoredComposerText(box, preserveWhitespace = false) {
    if (!box?.childNodes) {
      const text = typeof box?.innerText === 'string' ? box.innerText : box?.textContent || '';
      return preserveWhitespace ? text : text.trim();
    }
    const blocks = /^(P|DIV|LI|PRE|BLOCKQUOTE|H[1-6])$/;
    const read = (node) => {
      if (node.nodeType === 3) return { text: node.nodeValue || '', synthetic: false };
      if (/^(STYLE|SCRIPT|NOSCRIPT|TEMPLATE)$/.test(node.nodeName)) return { text: '', synthetic: false };
      if (node.nodeName === 'BR') return { text: '\n', synthetic: false };
      let text = '', synthetic = false;
      for (const child of node.childNodes || []) {
        if (blocks.test(child.nodeName) && text && !text.endsWith('\n')) {
          text += '\n'; synthetic = true;
        }
        const next = read(child);
        if (next.text) { text += next.text; synthetic = next.synthetic; }
        if (blocks.test(child.nodeName) && !text.endsWith('\n')) {
          text += '\n'; synthetic = true;
        }
      }
      return { text, synthetic };
    };
    const { text, synthetic } = read(box);
    // Only discard the boundary break introduced by this DOM traversal, not authored spaces.
    return preserveWhitespace ? (synthetic ? text.slice(0, -1) : text) : text.trim();
  }

  function promptMatches(box, value) {
    return Boolean(box && typeof value === 'string' && value &&
      compact(authoredComposerText(box)) === compact(value));
  }

  function preparedPromptMatches(value) {
    return Boolean(
      typeof value === 'string' &&
      value &&
      composerWritable() &&
      !generating() &&
      promptMatches(composer(), value)
    );
  }

  // Persist only bounded fingerprints of verified native insertions, never task text or claim tokens.
  // A fresh-chat draft may be restored in another tab. Existing threads have their own scope.
  const DRAFT_JOURNAL = 'moondesk-owned-drafts-v1';
  const DRAFT_TTL = 7 * 24 * 60 * 60 * 1000;
  const DRAFT_LIMIT = 48;
  const touchedRoutes = new Set();
  let preparedDraft = null;
  let pendingDraft = null;
  let retainedDraft = null;
  let draftRevision = 0;
  const draftInteractionRevision = () => draftRevision;
  let nativeEditing = false;
  const draftRoute = () => location.pathname;
  const ownershipRoute = () => conversationIdFromPath()?.toLowerCase() ||
    (location.pathname === '/' ? 'fresh' : null);
  // This page-storage value is only a denial fence, never proof of ownership.
  // Rotate synchronously on takeover so a reload cannot race the background
  // revocation. Missing/cleared storage never revives an old journal entry.
  const draftEpochKey = route => 'moondesk-owned-draft-epoch-v1:' + route;
  function draftEpoch(route, rotate = false) {
    if (!route) return null;
    try {
      const key = draftEpochKey(route);
      let epoch = localStorage.getItem(key);
      if (rotate || !/^[a-f0-9-]{36}$/i.test(epoch || '')) {
        epoch = crypto.randomUUID();
        localStorage.setItem(key, epoch);
      }
      return localStorage.getItem(key) === epoch ? epoch : null;
    } catch { return null; }
  }
  const draftScope = (account) => /^[a-f0-9]{64}$/i.test(account || '')
    ? account.toLowerCase() + ':' + (conversationIdFromPath() || (location.pathname === '/' ? 'fresh' : 'unsupported'))
    : null;
  const exactDraft = (box) => {
    const text = authoredComposerText(box, true).replace(/\r\n/g, '\n');
    return text.trim() ? text : '';
  };

  function hasComposerAttachments(box = composer()) {
    const form = box?.closest('form');
    if (!form) return true;
    // Upload tiles may be siblings of the editor. Treat unknown rich content as foreign.
    const host = form.parentElement || form;
    const selector = '[data-composer-attachments], [data-inline-file-uploading], [role="progressbar"], ' +
      '[data-testid="file-attachment"], [data-testid*="attachment-preview" i], [data-testid*="file-preview" i], ' +
      '[data-testid*="remove-file" i], [data-testid*="remove-attachment" i], ' +
      '[role="group"][aria-label]:has([data-default-action="true"] button), ' +
      'button[aria-label^="Remove file" i], button[aria-label^="Remove attachment" i], ' +
      'button[aria-label^="Remove image" i]';
    return [...host.querySelectorAll(selector)].some(node =>
      renderedComposerNode(node) && (!node.matches('[data-composer-attachments]') || node.childElementCount > 0)
    ) || [...host.querySelectorAll('input[type="file"]')].some(node => node.files?.length) ||
      Boolean(box.querySelector('[contenteditable="false"], img, video, [data-type="mention"]'));
  }

  for (const event of ['beforeinput', 'input', 'change', 'keydown', 'paste', 'drop', 'pointerdown']) {
    document.addEventListener(event, (e) => {
      if (!e.isTrusted || (nativeEditing && (event === 'beforeinput' || event === 'input'))) return;
      const box = composer();
      const form = box?.closest('form');
      if (box && (box.contains(e.target) || (form && form.contains(e.target) &&
          ['change', 'paste', 'drop'].includes(event)))) {
        touchedRoutes.add(draftRoute());
        draftRevision++;
        const receipt = pendingDraft || preparedDraft || retainedDraft;
        pendingDraft = null;
        preparedDraft = null;
        retainedDraft = null;
        const route = ownershipRoute();
        if (route) {
          // Revoke even a restored draft whose receipt lives only in storage.
          // Route-wide invalidation is deliberately conservative across accounts.
          draftEpoch(route, true);
          void chrome.runtime.sendMessage({ type: 'MOONDESK_REVOKE_DRAFT_ROUTE', route }).catch(() => {});
        }
        if (receipt?.route === draftRoute()) {
          for (const digest of receipt.digests) {
            void chrome.runtime.sendMessage({ type: 'MOONDESK_FORGET_OWNED_DRAFT',
              scope: receipt.scope, digest }).catch(() => {});
          }
        }
      }
    }, true);
  }

  async function draftDigest(text) {
    const bytes = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(text));
    return Array.from(new Uint8Array(bytes), b => b.toString(16).padStart(2, '0')).join('');
  }

  // The provider can restore literal prompts with one layer of Markdown escapes.
  // Do not collapse whitespace or strip arbitrary characters: only the known
  // escape pairs, and only when the resulting bytes match a prior exact receipt.
  function restoredMarkdownText(text) {
    return text.replace(/\\([!-/:-@[-`{-~]|\n)/g, '$1');
  }

  async function readDraftJournal() {
    const saved = (await chrome.storage.local.get(DRAFT_JOURNAL))[DRAFT_JOURNAL];
    return (Array.isArray(saved) ? saved : []).filter(entry =>
      entry && typeof entry.scope === 'string' && /^[a-f0-9]{64}$/.test(entry.digest || '') &&
      Number.isFinite(entry.at) && entry.at <= Date.now() && Date.now() - entry.at < DRAFT_TTL
    ).slice(-DRAFT_LIMIT);
  }

  // Compare against the original authorized prompt using the same whitespace
  // equivalence as native insertion verification, not a transient DOM snapshot.
  // This is only valid for a draft we just inserted/verified under an unchanged
  // interaction revision. Existing draft ownership still requires exact receipts.
  function preparedDraftCurrent(value) {
    const box = composer();
    if (!preparedDraft || preparedDraft.route !== draftRoute() ||
        preparedDraft.revision !== draftRevision || preparedDraft.expected !== value ||
        draftEpoch(preparedDraft.scope.slice(65)) !== preparedDraft.epoch ||
        !box?.isConnected || hasComposerAttachments(box) ||
        !preparedPromptMatches(value)) return false;
    if (exactDraft(box) !== preparedDraft.initialText) preparedDraft.representationChanged = true;
    if (box !== preparedDraft.box) {
      if (preparedDraft.rebound) return false;
      preparedDraft.box = box;
      preparedDraft.rebound = true;
    }
    return true;
  }

  async function insertPrompt(value, { accountFingerprint, stillCurrent = () => true, failure = () => {} } = {}) {
    const reject = reason => { failure(reason); return false; };
    const box = composer(), route = draftRoute(), scope = draftScope(accountFingerprint), revision = draftRevision;
    if (!visible(box) || !composerWritable() || generating() || typeof value !== 'string' || !value) return reject('composer_not_ready');
    if (!scope || scope.endsWith(':unsupported')) return reject('draft_scope_unconfirmed');
    if (!stillCurrent()) return reject('composer_user_interaction');
    if (hasComposerAttachments(box)) return reject('composer_attachments');
    const epoch = draftEpoch(scope.slice(65));
    if (!epoch) return reject('draft_ownership_unconfirmed:epoch');
    const existing = exactDraft(box);
    if (existing && touchedRoutes.has(route)) return reject('composer_user_interaction');
    if (!existing && composerText(box)) return reject('composer_text_ambiguous');
    const sameRoute = () => draftRoute() === route && revision === draftRevision && draftEpoch(scope.slice(65)) === epoch;
    const changeReason = () => {
      if (draftRoute() !== route) return 'route_changed';
      if (revision !== draftRevision || draftEpoch(scope.slice(65)) !== epoch) return 'trusted_interaction';
      if (!stillCurrent()) return 'launch_authority_lost';
      const current = composer();
      if (!current?.isConnected) return 'editor_missing';
      if (!box.isConnected || current !== box) return 'editor_replaced';
      if (!composerWritable()) return 'editor_readonly';
      if (generating()) return 'generating';
      if (hasComposerAttachments(box)) return 'attachments_present';
      if (exactDraft(box) !== existing || (!existing && composerText(box))) return 'text_changed';
      return null;
    };
    let receipt;
    let journalStage = 'read';
    try {
      const journal = await readDraftJournal();
      journalStage = 'lookup';
      if (existing) {
        let digest = await draftDigest(existing);
        const known = () => journal.some(entry => entry.scope === scope && entry.digest === digest && entry.epoch === epoch);
        if (!known()) {
          const restored = restoredMarkdownText(existing);
          if (restored === existing) return reject('existing_draft');
          digest = await draftDigest(restored);
          if (!known()) return reject('existing_draft');
        }
        if (!sameRoute() && draftRoute() === route) {
          await chrome.runtime.sendMessage({ type: 'MOONDESK_FORGET_OWNED_DRAFT', scope, digest });
          return reject('composer_user_interaction');
        }
      }
      const beforeEdit = changeReason();
      if (beforeEdit) return reject('composer_changed:before_edit:' + beforeEdit);
      const expected = value.replace(/\r\n/g, '\n');
      if (existing !== expected && !nativeInsertPrompt(box, value, changeReason, reject)) return false;

      // The native editor can be replaced by React as part of the edit itself. Follow
      // exactly one replacement only when it shows the authorized text with no user activity.
      const inserted = composer();
      if (!sameRoute() || !inserted?.isConnected || !composerWritable() || generating() ||
          hasComposerAttachments(inserted) || !promptMatches(inserted, value)) return reject('text_mismatch');
      const text = exactDraft(inserted);
      const disposition = !existing ? 'empty' : existing === expected ? 'owned_reused' : 'owned_replaced';
      receipt = { route, scope, epoch, revision, expected: value, box: inserted, initialText: text,
        representationChanged: false, routeReconciled: false, rebound: inserted !== box, disposition,
        digests: new Set(), recordedTexts: new Set() };
      const stabilityReason = () => {
        if (draftRoute() !== route) return 'route_changed';
        if (revision !== draftRevision || draftEpoch(scope.slice(65)) !== epoch) return 'trusted_interaction';
        const current = composer();
        if (!current?.isConnected) return 'editor_missing';
        if (!composerWritable()) return 'editor_readonly';
        if (generating()) return 'generating';
        if (hasComposerAttachments(current)) return 'attachments_present';
        if (!promptMatches(current, value)) {
          return restoredMarkdownText(exactDraft(current)) !== exactDraft(current) &&
            compact(restoredMarkdownText(exactDraft(current))) === compact(value)
            ? 'markdown_representation_changed' : 'text_changed';
        }
        if (exactDraft(current) !== receipt.initialText) receipt.representationChanged = true;
        if (current !== receipt.box) {
          if (receipt.rebound) return 'editor_replaced_again';
          receipt.box = current;
          receipt.rebound = true;
        }
        return null;
      };
      pendingDraft = receipt;
      retainedDraft = receipt;
      // Preserve exact fingerprints of representations actually observed, including
      // a renderer's whitespace-only rewrite during asynchronous hashing/storage.
      // Never broaden stale-draft ownership to arbitrary whitespace variants.
      let snapshot = text;
      for (let attempt = 0; attempt < 3; attempt++) {
        journalStage = 'digest';
        const digest = await draftDigest(snapshot);
        const beforeRecord = stabilityReason();
        if (beforeRecord) return reject('composer_changed:before_record:' + beforeRecord);
        receipt.digests.add(digest);
        journalStage = 'record_transport';
        const recorded = await chrome.runtime.sendMessage({
          type: 'MOONDESK_RECORD_OWNED_DRAFT', scope, digest, epoch
        });
        if (recorded?.ok !== true) {
          const allowed = new Set([
            'draft_receipt_invalid', 'draft_sender_not_top_frame', 'draft_sender_inactive',
            'draft_sender_origin_invalid', 'draft_scope_unconfirmed', 'draft_tab_route_mismatch',
            'draft_document_probe_failed', 'draft_document_route_mismatch',
            'draft_journal_read_failed', 'draft_journal_write_failed'
          ]);
          const reason = allowed.has(recorded?.error) ? recorded.error : 'unconfirmed_response';
          return reject('draft_ownership_unconfirmed:record:' + reason);
        }
        if (recorded.result !== true && recorded.result?.recorded !== true) {
          return reject('draft_ownership_unconfirmed:record:invalid_response');
        }
        receipt.routeReconciled ||= recorded.result?.routeReconciled === true;
        receipt.recordedTexts.add(snapshot);
        const afterRecord = stabilityReason();
        if (afterRecord) return reject('composer_changed:after_record:' + afterRecord);
        const current = exactDraft(composer());
        if (receipt.recordedTexts.has(current)) break;
        if (attempt === 2) return reject('composer_changed:after_record:representation_unstable');
        snapshot = current;
      }
      // Ownership is recorded independently of Send authority: a canceled launch can leave
      // our verified edit behind, but it must never continue to Send.
      if (!stillCurrent()) return reject('composer_changed:after_record:launch_authority_lost');
      preparedDraft = receipt;
      return true;
    } catch { return reject('draft_ownership_unconfirmed:' + journalStage); }
    finally { if (pendingDraft === receipt) pendingDraft = null; }
  }

  function nativeInsertPrompt(box, value, changeReason, reject) {
    try {
      box.focus();
      const selection = document.getSelection();
      if (!selection) return reject('selection_missing');
      selection.selectAllChildren(box);
      const fragment = document.createElement('p');
      // The shell Markdown serializer needs the native literal-paste mark to preserve
      // original text and hard line breaks rather than escaping the prompt.
      const host = box.matches('[data-composer-markdown]') &&
        box.closest('form[data-chatgpt-composer]')
        ? document.createElement('span') : fragment;
      if (host !== fragment) {
        host.setAttribute('data-prompt-literal-paste', '');
        fragment.append(host);
      }
      value.split('\n').forEach((line, index) => {
        if (index) host.append(document.createElement('br'));
        host.append(document.createTextNode(line));
      });
      // One native edit, only while the same editor owns the browser selection.
      const beforeNative = changeReason();
      if (beforeNative) return reject('composer_changed:before_native:' + beforeNative);
      if (document.activeElement !== box) return reject('composer_not_focused');
      if (!selection.rangeCount || !box.contains(selection.anchorNode) ||
          !box.contains(selection.focusNode)) return reject('selection_changed');
      nativeEditing = true;
      try {
        if (!document.execCommand('insertHTML', false, fragment.innerHTML)) return reject('native_edit_rejected');
      } finally { nativeEditing = false; }
      // The native edit supplies its own input event; no duplicate synthetic input.
      return true;
    } catch {
      return reject('insertion_exception');
    }
  }

  function workerEvidence(marker) {
    return {
      conversationId: conversationIdFromPath(),
      conversationUrl: location.href,
      projectId: projectIdFromPath(),
      markerPresent: taskMarkerPresent(marker),
      generating: generating(),
      userTurnCount: userMessages().length,
      assistantTurnCount: assistantMessages().length,
      composerEmpty: composerText().length === 0 && authoredComposerText(composer()).length === 0 && !hasComposerAttachments()
    };
  }

  async function commitSendOnce(expectedPrompt, marker, stillCurrent = () => true) {
    if (!stillCurrent()) return { state: 'failed', reason: 'prepared_launch_target_changed' };
    let box = composer();
    if (!box || !composerWritable() || generating()) return { state: 'failed', reason: 'composer_not_ready' };
    if (!preparedDraftCurrent(expectedPrompt)) {
      return { state: 'failed', reason: 'prepared_prompt_changed' };
    }
    const routeChanged = {};
    const button = await waitFor(() => {
      if (!stillCurrent()) return routeChanged;
      const value = sendButton();
      return value && !value.disabled && value.getAttribute('aria-disabled') !== 'true' ? value : null;
    }, 8000);
    if (button === routeChanged) return { state: 'failed', reason: 'prepared_launch_target_changed' };
    if (!button) return { state: 'failed', reason: 'send_button_unavailable' };

    const baseline = {
      sourceUrl: location.href,
      conversationId: conversationIdFromPath(),
      projectId: projectIdFromPath(),
      userTurnCount: userMessages().length,
      assistantTurnCount: assistantMessages().length,
      markerPresent: taskMarkerPresent(marker),
      composerHadPrompt: true,
      draftDisposition: preparedDraft?.disposition || null,
      draftRepresentationChanged: preparedDraft?.representationChanged === true,
      draftRouteReconciled: preparedDraft?.routeReconciled === true
    };

    // Let synchronous React input work settle, then re-prove both the exact draft and native
    // control at the irreversible boundary. Returning "committed" before a delayed timer click
    // made the background believe Send happened even when a hidden tab throttled that timer.
    await Promise.resolve();
    box = composer();
    const currentButton = sendButton();
    if (!stillCurrent()) return { state: 'failed', reason: 'prepared_launch_target_changed' };
    if (
      !box ||
      !composerWritable() ||
      generating() ||
      !preparedDraftCurrent(expectedPrompt) ||
      !currentButton ||
      currentButton !== button ||
      currentButton.disabled ||
      currentButton.getAttribute('aria-disabled') === 'true'
    ) {
      return { state: 'failed', reason: 'prepared_prompt_changed_before_send' };
    }
    baseline.draftRepresentationChanged = preparedDraft.representationChanged;
    preparedDraft = null;
    currentButton.click();
    return { state: 'committed', baseline };
  }

  function context() {
    const projectId = projectIdFromPath();
    if (!projectId) {
      return {
        projectId: null,
        sourceUrl: location.href,
        conversationId: conversationIdFromPath(),
        projectUrl: null,
        generating: generating()
      };
    }
    const link = projectLink(projectId);
    return {
      projectId,
      sourceUrl: location.href,
      conversationId: conversationIdFromPath(),
      projectUrl: link?.href || projectHomeUrl(),
      generating: generating()
    };
  }

  window.MOONDESK_CHATGPT_DOM = {
    context,
    correlationEvidence: readCorrelationEvidence,
    projectIdFromPath,
    conversationIdFromPath,
    taskMarkerPresent,
    inspectModelSettings,
    selectModelSettings,
    visibleModelSelection,
    selectedModelAndEffort,
    preparedPromptMatches,
    draftInteractionRevision,
    insertPrompt,
    workerEvidence,
    commitSendOnce,
    stopGeneration,
    waitForComposerReady,
    composerReady: () => composerWritable() && !generating()
  };
})();
