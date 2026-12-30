(function () {
  var btns = [];
  var disabledBtns = [];
  var bodies = [];
  var hasCaptcha = false;
  var ageCombos = [];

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

  function inspectDoc(doc) {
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

      var els = doc.querySelectorAll('button, a[role="button"], a[data-component], input[type="button"], input[type="submit"]');
      for (var i = 0; i < els.length; i++) {
        var el = els[i];
        if (!visIn(win, el)) continue;
        var t = (el.textContent || el.value || '').trim().replace(/\s+/g, ' ');
        if (!t || t.length >= 80) continue;
        var dis = !!el.disabled || el.getAttribute('aria-disabled') === 'true';
        if (dis) {
          if (disabledBtns.indexOf(t) === -1) disabledBtns.push(t);
        } else if (btns.indexOf(t) === -1) {
          btns.push(t);
        }
      }
      var combos = doc.querySelectorAll('[role="combobox"], select');
      for (var k = 0; k < combos.length; k++) {
        var co = combos[k];
        if (!visIn(win, co)) continue;
        var label = (co.getAttribute('aria-label') || co.getAttribute('name') || co.textContent || '')
          .trim().replace(/\s+/g, ' ').slice(0, 24);
        if (label && ageCombos.indexOf(label) === -1) ageCombos.push(label);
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
          if (idoc) inspectDoc(idoc);
        } catch (e) {}
      }
    } catch (e) {}
  }

  inspectDoc(document);

  return JSON.stringify({
    url: location.href,
    body: bodies.join('\n').toLowerCase(),
    btns: btns.slice(0, 80),
    disabledBtns: disabledBtns.slice(0, 40),
    ageCombos: ageCombos.slice(0, 8),
    hasCaptcha: hasCaptcha
  });
})()
