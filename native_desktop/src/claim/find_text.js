(function (text) {
  var target = (text || '').toLowerCase().trim();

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

  function find(doc, ox, oy) {
    if (!doc) return null;
    var win = doc.defaultView || window;
    var els = doc.querySelectorAll('button, a[role="button"], a[data-component], input[type="button"], input[type="submit"]');
    for (var pass = 0; pass < 2; pass++) {
      for (var i = 0; i < els.length; i++) {
        var el = els[i];
        if (el.disabled || el.getAttribute('aria-disabled') === 'true') continue;
        if (!visIn(win, el)) continue;
        var t = (el.textContent || el.value || '').trim().replace(/\s+/g, ' ').toLowerCase();
        if (!t) continue;
        if (pass === 0 ? t === target : (t.indexOf(target) !== -1 || target.indexOf(t) !== -1)) {
          try { el.scrollIntoView({ block: 'center', inline: 'center' }); } catch (e) {}
          var r = el.getBoundingClientRect();
          return { x: ox + r.left + r.width / 2, y: oy + r.top + r.height / 2 };
        }
      }
    }
    var iframes = doc.querySelectorAll('iframe');
    for (var j = 0; j < iframes.length; j++) {
      var f = iframes[j];
      if (!visIn(win, f)) continue;
      try {
        var idoc = f.contentDocument || (f.contentWindow && f.contentWindow.document);
        if (idoc) {
          var fr = f.getBoundingClientRect();
          var res = find(idoc, ox + fr.left, oy + fr.top);
          if (res) return res;
        }
      } catch (e) {}
    }
    return null;
  }

  var pos = find(document, 0, 0);
  return pos ? JSON.stringify(pos) : null;
})("__TEXT__")
