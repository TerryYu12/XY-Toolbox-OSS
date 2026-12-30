(function () {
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
  var out = [];
  var els = document.querySelectorAll('[role="combobox"], select');
  for (var i = 0; i < els.length; i++) {
    var el = els[i];
    if (!visIn(window, el)) continue;
    var r = el.getBoundingClientRect();
    out.push({
      label: (el.getAttribute('aria-label') || el.getAttribute('name') || '').trim(),
      text: (el.textContent || '').trim().slice(0, 24),
      x: r.left + r.width / 2,
      y: r.top + r.height / 2
    });
  }
  return JSON.stringify(out);
})()
