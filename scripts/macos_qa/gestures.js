// The same surface in both windows makes a misrouted gesture observable.
{
  const area = document.createElement("div");
  area.style = "position:absolute; left:266px; top:96px; width:240px; height:80px; background:#ddd";
  area.setAttribute("role", "group");
  area.setAttribute("aria-label", "Gesture track");
  area.innerHTML = '<div role="img" aria-label="Drag token" style="position:absolute;left:0;top:10px;width:60px;height:60px;background:navy"></div>' +
    '<div role="menu" hidden style="position:absolute;top:85px;background:white"><button role="menuitem">Inspect token</button></div>';
  document.body.append(area);
  const token = area.firstElementChild;
  const menu = area.lastElementChild;
  const report = text => document.title = label + " " + text;
  const x = e => Math.round(e.clientX - area.getBoundingClientRect().left);
  const indicator = document.createElement("span");
  indicator.setAttribute("role", "img");
  indicator.style = "position:absolute;left:90px;top:10px;width:60px;height:60px";
  area.append(indicator);
  let held = false, moves = 0, drops = 0, menus = 0, hovers = 0;
  area.onmousemove = e => {
    if (!e.isTrusted) return;
    if (held) {
      token.style.left = (x(e) - 30) + "px";
      moves++;
    } else if (e.buttons === 0 && x(e) === 120 && indicator.matches(":hover") &&
               !indicator.hasAttribute("aria-label")) {
      indicator.setAttribute("aria-label", "Hover " + ++hovers);
      area.style.background = "gold";
      report("hover " + x(e));
    }
  };
  indicator.onmouseleave = () => {
    area.style.background = "#ddd";
    indicator.removeAttribute("aria-label");
  };
  menu.querySelector("button").onclick = e => {
    if (!e.isTrusted) return;
    menu.hidden = true;
    token.style.left = "0px";
    moves = 0;
    report("dismissed " + menus);
  };
  token.onmousedown = e => {
    if (e.isTrusted && e.button === 0 && e.buttons === 1 && x(e) === 30) {
      held = true;
      report("held");
    }
  };
  area.onmouseup = e => {
    if (held && e.isTrusted && e.button === 0 && e.buttons === 0 && moves) {
      held = false;
      const left = token.getBoundingClientRect().left - area.getBoundingClientRect().left;
      report("drop " + ++drops + " left=" + left + " up=" + x(e));
    }
  };
  area.oncontextmenu = e => {
    e.preventDefault();
    if (e.isTrusted && e.button === 2) {
      menu.hidden = false;
      menu.style.left = x(e) + "px";
      if (menu.offsetHeight) report("menu " + ++menus + " at " + x(e));
    }
  };
}

// Electron changes the target's frame or closes it during the hold.
if (label === "SkyTarget") {
  let interruption;
  document.addEventListener("mousedown", event => {
    const track = event.target.closest('[aria-label="Gesture track"]');
    if (!track || !event.isTrusted || event.button !== 0) return;
    const point = Math.round(event.clientX - track.getBoundingClientRect().left);
    interruption = {60: "cancel", 90: "move", 45: "close"}[point];
    if (interruption) document.title = label + " hold " + interruption;
  });
  document.addEventListener("mouseup", event => {
    if (interruption && event.isTrusted && event.button === 0 && !event.buttons) {
      const track = document.querySelector('[aria-label="Gesture track"]');
      const released = event.clientX - track.getBoundingClientRect().left;
      document.title = label + (released < 200 ? " released " : " completed ") + interruption;
      interruption = undefined;
    }
  });
}
