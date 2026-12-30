(function (target) {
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
  var els = document.querySelectorAll('[role="option"]');
  for (var i = 0; i < els.length; i++) {
    var el = els[i];
    if (!visIn(window, el)) continue;
    var text = (el.textContent || '').trim();
    var digits = text.replace(/[^0-9]/g, '');
    if (!digits) continue;
    var num = parseInt(digits, 10);
    if (num !== target) continue;
    try { el.scrollIntoView({ block: 'center', inline: 'center' }); } catch (e) {}
    var r = el.getBoundingClientRect();
    return JSON.stringify({ x: r.left + r.width / 2, y: r.top + r.height / 2, text: text.slice(0, 30) });
  }
  return null;
})(__TARGET__)
