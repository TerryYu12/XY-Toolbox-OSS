(function () {
  var btns = [];
  var disabledBtns = [];
  var bodies = [];
  var hasCaptcha = false;
  var ageCombos = [];

  var TOTAL_LABELS = {
    'total': 1, 'order total': 1, 'total:': 1, 'order total:': 1,
    '总计': 1, '合计': 1, '订单总额': 1, '订单总计': 1, '總計': 1
  };
  var OWNED_RE = /^(in library|in your library|已在库中|在库中|已拥有)$/i;
  var SKIP_TAGS = { SCRIPT: 1, STYLE: 1, TEMPLATE: 1, NOSCRIPT: 1 };

  function visIn(win, el) {
    try {
      var r = el.getBoundingClientRect();
      if (r.width < 2 || r.height < 2) return false;
      var p = el;
      var root = win.document.documentElement;
      while (p && p !== root && p !== win.document.body) {
        var cs = win.getComputedStyle(p);
        if (!cs || cs.display === 'none' || cs.visibility === 'hidden'
            || parseFloat(cs.opacity) === 0) return false;
        p = p.parentElement;
      }
      return true;
    } catch (e) { return false; }
  }

  function cleanText(s) {
    return String(s || '').trim().replace(/\s+/g, ' ');
  }

  function renderedNoScript(el) {
    try {
      var doc = el.ownerDocument || document;
      var w = doc.createTreeWalker(el, 4);
      var out = [];
      var node;
      while ((node = w.nextNode())) {
        var pe = node.parentElement;
        if (pe && SKIP_TAGS[pe.tagName]) continue;
        var t = node.nodeValue || '';
        if (t) out.push(t);
      }
      return cleanText(out.join(' '));
    } catch (e) {
      return cleanText(el.innerText || el.textContent || '');
    }
  }

  function collectButtons(doc, win, outBtns, outDis, maxB, maxD) {
    var els = doc.querySelectorAll('button, a[role="button"], a[data-component], input[type="button"], input[type="submit"]');
    for (var i = 0; i < els.length; i++) {
      var el = els[i];
      if (!visIn(win, el)) continue;
      var t = cleanText(el.textContent || el.value || '');
      if (!t || t.length >= 80) continue;
      var dis = !!el.disabled || el.getAttribute('aria-disabled') === 'true';
      if (dis) {
        if (outDis.length < maxD && outDis.indexOf(t) === -1) outDis.push(t);
      } else {
        if (outBtns.length < maxB && outBtns.indexOf(t) === -1) outBtns.push(t);
      }
    }
  }

  function collectTotalTexts(doc, win) {
    var out = [];
    try {
      var all = doc.body ? doc.body.querySelectorAll('*') : [];
      for (var i = 0; i < all.length && out.length < 8; i++) {
        var el = all[i];
        if (el.children.length > 0 || SKIP_TAGS[el.tagName]) continue;
        var lt = cleanText(el.textContent || '');
        if (!lt || !TOTAL_LABELS[lt.toLowerCase()]) continue;
        if (!visIn(win, el)) continue;
        var row = el.parentElement;
        for (var d = 0; row && d < 3; d++, row = row.parentElement) {
          var rt = renderedNoScript(row);
          var ix = rt.lastIndexOf(lt);
          var rest = cleanText(ix >= 0 ? (rt.slice(0, ix) + ' ' + rt.slice(ix + lt.length)) : rt);
          if (!rest && row.children.length <= 1) continue;
          if (rest && out.indexOf(rest) === -1) out.push(rest.slice(0, 80));
          break;
        }
      }
    } catch (e) {}
    return out;
  }

  var checkout = {
    active: false,
    btns: [],
    disabledBtns: [],
    totalTexts: [],
    body: '',
    hasPin: false,
    errorText: ''
  };
  var checkoutBodies = [];

  function inspectCheckoutDoc(doc) {
    if (!doc) return;
    var win = doc.defaultView || window;
    var cBtns = [];
    var cDis = [];
    var cTotals = collectTotalTexts(doc, win);
    var cPin = false;
    var cErr = '';
    var cBody = '';
    try {
      collectButtons(doc, win, cBtns, cDis, 40, 40);
      cPin = !!doc.querySelector('.payment-pin-code');
      var errEl = doc.querySelector('.payment__errors');
      if (errEl && visIn(win, errEl)) cErr = cleanText(errEl.innerText || errEl.textContent || '').slice(0, 200);
      var b = (doc.body && (doc.body.innerText || doc.body.textContent)) || '';
      if (b && b.length < 6000 && !/errors\.com\.epicgames/i.test(b)) {
        cBody = b.slice(0, 2000).toLowerCase();
      }
    } catch (e) {}

    var path = '';
    try { path = String(doc.location && doc.location.pathname || ''); } catch (e) {}
    var hasPath = /\/(checkout|purchase)(\/|$)/i.test(path);
    if (hasPath || cBtns.length || cDis.length || cTotals.length || cPin || cErr) {
      checkout.active = true;
      for (var i = 0; i < cBtns.length && checkout.btns.length < 40; i++) {
        if (checkout.btns.indexOf(cBtns[i]) === -1) checkout.btns.push(cBtns[i]);
      }
      for (var j = 0; j < cDis.length && checkout.disabledBtns.length < 40; j++) {
        if (checkout.disabledBtns.indexOf(cDis[j]) === -1) checkout.disabledBtns.push(cDis[j]);
      }
      for (var k = 0; k < cTotals.length && checkout.totalTexts.length < 8; k++) {
        if (checkout.totalTexts.indexOf(cTotals[k]) === -1) checkout.totalTexts.push(cTotals[k]);
      }
      if (cPin) checkout.hasPin = true;
      if (cErr && !checkout.errorText) checkout.errorText = cErr;
      if (cBody) checkoutBodies.push(cBody);
    }
  }

  function inspectDoc(doc, isChildFrame) {
    if (!doc) return;
    var win = doc.defaultView || window;
    try {
      var capSel = 'iframe[src*="hcaptcha"], iframe[src*="captcha"], '
        + '#h_captcha_challenge_egs_quick_purchase_prod, #h_captcha_checkbox_egs_quick_purchase_prod, '
        + '[id*="h_captcha_challenge"], [id*="h_captcha_checkbox"], div[class*="captcha"]';
      var caps = doc.querySelectorAll(capSel);
      for (var c = 0; c < caps.length; c++) {
        if (visIn(win, caps[c])) { hasCaptcha = true; break; }
      }
      var b = (doc.body && (doc.body.innerText || doc.body.textContent)) || '';
      if (b && b.length < 6000 && !/errors\.com\.epicgames/i.test(b)) {
        bodies.push(b.slice(0, 2000));
      }

      collectButtons(doc, win, btns, disabledBtns, 80, 40);

      var combos = doc.querySelectorAll('[role="combobox"], select');
      for (var k = 0; k < combos.length; k++) {
        var co = combos[k];
        if (!visIn(win, co)) continue;
        var label = cleanText(co.getAttribute('aria-label') || co.getAttribute('name') || co.textContent || '').slice(0, 24);
        if (label && ageCombos.indexOf(label) === -1) ageCombos.push(label);
      }

      if (isChildFrame) {
        inspectCheckoutDoc(doc);
      }
    } catch (e) {}

    try {
      var iframes = doc.querySelectorAll('iframe');
      for (var j = 0; j < iframes.length; j++) {
        var f = iframes[j];
        if (!visIn(win, f)) continue;
        if (f.src && (f.src.indexOf('hcaptcha') !== -1 || f.src.indexOf('captcha') !== -1)) {
          hasCaptcha = true;
        }
        try {
          var idoc = f.contentDocument || (f.contentWindow && f.contentWindow.document);
          if (idoc) inspectDoc(idoc, true);
        } catch (e) {}
      }
    } catch (e) {}
  }

  inspectDoc(document, false);
  if (/\/(checkout|purchase)(\/|$)/i.test(location.pathname || '')) {
    inspectCheckoutDoc(document);
  }
  checkout.body = checkoutBodies.join('\n');

  var cta = null;
  var ctaDisabled = false;
  try {
    var ctaEl = document.querySelector('button[data-testid="purchase-cta-button"]');
    if (ctaEl && visIn(window, ctaEl)) {
      var ct = cleanText(ctaEl.textContent || ctaEl.value || '');
      if (ct) {
        cta = ct;
        ctaDisabled = !!ctaEl.disabled || ctaEl.getAttribute('aria-disabled') === 'true';
      }
    }
  } catch (e) {}

  var ownedCount = 0;
  try {
    var topBtns = document.querySelectorAll('button, [role="button"]');
    for (var m = 0; m < topBtns.length; m++) {
      if (!visIn(window, topBtns[m])) continue;
      var bt = cleanText(topBtns[m].textContent || topBtns[m].value || '');
      if (bt && OWNED_RE.test(bt)) ownedCount++;
    }
  } catch (e) {}

  var launcherPrompt = false;
  try {
    launcherPrompt = !!document.querySelector(
      '#launcher-onboard-install-prompt-title, #launcher-onboard-rewards-intro-title, #launcher-onboard-install-retry-title'
    );
  } catch (e) {}

  var contentGate = '';
  try {
    var cg = document.querySelector('[data-testid="content-gate"]');
    if (cg && visIn(window, cg)) {
      contentGate = cleanText((cg.getAttribute('aria-label') || '') + ' ' + (cg.innerText || cg.textContent || '')).slice(0, 400);
    }
  } catch (e) {}

  return JSON.stringify({
    url: location.href,
    body: bodies.join('\n').toLowerCase(),
    btns: btns.slice(0, 80),
    disabledBtns: disabledBtns.slice(0, 40),
    ageCombos: ageCombos.slice(0, 8),
    hasCaptcha: hasCaptcha,
    cta: cta,
    ctaDisabled: ctaDisabled,
    ownedCount: ownedCount,
    launcherPrompt: launcherPrompt,
    contentGate: contentGate,
    checkout: checkout
  });
})()
