(function (sel) {
  try {
    var el = document.querySelector(sel);
    if (el) { el.click(); return true; }
  } catch (e) {}
  return false;
})(__SEL__)
