(function (text) {
  var target = (text || '').toLowerCase().trim();

  function dispatchClick(el) {
    try { el.scrollIntoView({block: 'center', inline: 'center'}); } catch (e) {}
    var span = el.querySelector('span') || el;
    var rect = span.getBoundingClientRect();
    var evOpts = {
      bubbles: true,
      cancelable: true,
      view: window,
      clientX: rect.left + rect.width / 2,
      clientY: rect.top + rect.height / 2,
      button: 0,
      buttons: 1
    };
    try { el.focus(); } catch (e) {}
    try { span.dispatchEvent(new PointerEvent('pointerdown', evOpts)); } catch (e) {}
    try { span.dispatchEvent(new MouseEvent('mousedown', evOpts)); } catch (e) {}
    try { span.dispatchEvent(new PointerEvent('pointerup', evOpts)); } catch (e) {}
    try { span.dispatchEvent(new MouseEvent('mouseup', evOpts)); } catch (e) {}
    try { span.click(); } catch (e) {}
    try { if (span !== el) el.click(); } catch (e) {}
    return 'clicked';
  }

  function searchDoc(doc) {
    if (!doc) return null;
    try {
      var els = doc.querySelectorAll('button, a[role="button"], input[type="button"], input[type="submit"]');
      for (var i = 0; i < els.length; i++) {
        var el = els[i];
        if (el.disabled || el.getAttribute('aria-disabled') === 'true') continue;
        var r = el.getBoundingClientRect();
        if (r.width < 5 || r.height < 5) continue;
        var t = (el.textContent || el.value || '').trim().replace(/\s+/g, ' ').toLowerCase();
        if (t === target) {
          return dispatchClick(el);
        }
      }
      for (var i = 0; i < els.length; i++) {
        var el = els[i];
        if (el.disabled || el.getAttribute('aria-disabled') === 'true') continue;
        var r = el.getBoundingClientRect();
        if (r.width < 5 || r.height < 5) continue;
        var t = (el.textContent || el.value || '').trim().replace(/\s+/g, ' ').toLowerCase();
        if (t.indexOf(target) !== -1 || target.indexOf(t) !== -1) {
          return dispatchClick(el);
        }
      }
    } catch (e) {}

    try {
      var iframes = doc.querySelectorAll('iframe');
      for (var j = 0; j < iframes.length; j++) {
        try {
          var idoc = iframes[j].contentDocument || (iframes[j].contentWindow && iframes[j].contentWindow.document);
          if (idoc) {
            var res = searchDoc(idoc);
            if (res) return res;
          }
        } catch (e) {}
      }
    } catch (e) {}
    return null;
  }

  return searchDoc(document) || 'not-found';
})("__TEXT__")
