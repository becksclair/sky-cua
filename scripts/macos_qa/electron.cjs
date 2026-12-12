// Only the disposable guest loads this local file. No debugger or renderer IPC.
const { app, BrowserWindow } = require("electron");
const path = require("node:path");
if (process.env.SKY_BOX !== "1") process.exit(2);

const windows = [];
app.whenReady().then(async () => {
  for (const [label, x] of [["SkyTarget", 100], ["SkySibling", 230]]) {
    const win = new BrowserWindow({ x, y: 120, width: 720, height: 440 });
    windows.push(win);
    let closes = 0;
    win.on("close", event => {
      // Keep the native traffic light test reversible and its window observable.
      event.preventDefault();
      win.setTitle(label + " closes=" + ++closes);
      console.log(label, "native close", closes);
    });
    win.on("page-title-updated", (_event, title) => {
      if (title === "SkyTarget hold move") win.setPosition(x + 10, 120, false);
      if (title === "SkyTarget hold close") win.destroy();
    });
    await win.loadFile(path.join(__dirname, process.env.SKY_QA_PAGE || "page.html"), { query: { label } });
  }
});
process.on("SIGTERM", () => app.exit());
