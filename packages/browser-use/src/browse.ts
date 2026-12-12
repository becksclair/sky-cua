import { API_SURFACE } from "./api.ts";
import type { BrowserCommand, CommandEnvelope } from "./commands.ts";

const methods: Partial<Record<BrowserCommand, string>> = {
  browser_user_claim_tab: "claimUserTab",
  browser_user_open_tabs: "getUserTabs",
  create_tab: "createTab",
  list_tabs: "getTabs",
};

export function browseRequest(command: CommandEnvelope, commands: readonly string[]) {
  if (!commands.includes(command.type)) throw new Error(`Browse command unavailable: ${command.type}`);
  const params = { ...command };
  if (command.type === "browser_user_claim_tab") {
    const tab = command.tab as { id?: unknown } | string;
    params.tab_id = typeof tab === "string" ? tab : tab.id;
    if (typeof params.tab_id !== "string") throw new Error("Browse requires a lent tab id");
  }
  return { method: methods[command.type] ?? "browseCommand", params };
}

export const browseLocatorTypes = {
  TextMatcher: "type TextMatcher = string; // Literal text only. Browse reserves >> for chaining.",
  LocatorLocatorOptions: "type LocatorLocatorOptions = Record<string, never>; // CSS only, without filters.",
};

// The proxy and await browser.documentation() share the same allowlist.
export function browseSupport(commands: readonly string[]) {
  const members: Record<string, BrowserCommand | true> = {
    "Browser.browserId": true, "Browser.capabilities": true, "Browser.documentation": true,
    "Browser.tabs": true, "Browser.user": "browser_user_open_tabs",
    "BrowserUser.claimTab": "browser_user_claim_tab", "BrowserUser.openTabs": "browser_user_open_tabs",
    "Tabs.get": true, "Tabs.list": "list_tabs", "Tabs.new": "create_tab", "Tabs.finalize": "finalize_tabs",
    "Tab.id": true, "Tab.title": "list_tabs", "Tab.url": "list_tabs", "Tab.close": "close_tab",
    "Tab.capabilities": true, "Tab.goto": "navigate_tab_url", "Tab.screenshot": "tab_screenshot",
    "Tab.cua": true, "Tab.dom_cua": "dom_cua_get_visible_dom", "Tab.playwright": "playwright_dom_snapshot",
    "CUAAPI.click": "cua_click", "CUAAPI.double_click": "cua_double_click",
    "CUAAPI.type": "cua_type", "CUAAPI.keypress": "cua_keypress", "CUAAPI.scroll": "cua_scroll",
    "DomCUAAPI.get_visible_dom": "dom_cua_get_visible_dom", "DomCUAAPI.click": "dom_cua_click",
    "DomCUAAPI.double_click": "dom_cua_double_click", "DomCUAAPI.type": "dom_cua_type",
    "DomCUAAPI.keypress": "dom_cua_keypress", "PlaywrightAPI.domSnapshot": "playwright_dom_snapshot",
  };
  const actions = {
    count: "playwright_locator_count",
    click: "playwright_locator_click",
    dblclick: "playwright_locator_dblclick",
  } satisfies Record<string, BrowserCommand>;
  for (const [member, command] of Object.entries(actions)) {
    members[`PlaywrightLocator.${member}`] = command;
  }
  if (Object.values(actions).some(command => commands.includes(command))) {
    members["Tab.playwright"] = true;
    members["PlaywrightAPI.frameLocator"] = members["PlaywrightFrameLocator.frameLocator"] = true;
    for (const scope of ["PlaywrightAPI", "PlaywrightLocator", "PlaywrightFrameLocator"]) {
      for (const builder of ["locator", "getByRole", "getByText", "getByTestId", "getByLabel", "getByPlaceholder"]) {
        members[`${scope}.${builder}`] = true;
      }
    }
  }

  const overrides: Record<string, boolean> = {};
  for (const [name, keys] of Object.entries(API_SURFACE)) {
    if (["Agent", "Browsers", "BrowserDocumentation", "Documentation"].includes(name)) continue;
    for (const key of keys) {
      const id = `${name}.${key}`;
      const required = members[id];
      overrides[id] = required === true || (required !== undefined && commands.includes(required));
    }
  }
  return overrides;
}
