(function (sel) {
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
    try {
      var el = doc.querySelector(sel);
      if (el && visIn(win, el)) {
        try { el.scrollIntoView({ block: 'center', inline: 'center' }); } catch (e) {}
        var r = el.getBoundingClientRect();
        return { x: ox + r.left + r.width / 2, y: oy + r.top + r.height / 2 };
      }
    } catch (e) {}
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
})(__SEL__)
