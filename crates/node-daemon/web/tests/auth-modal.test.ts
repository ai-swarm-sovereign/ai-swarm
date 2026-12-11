import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { AuthModalController, INVALID_TOKEN_MESSAGE } from "../src/dashboard/auth-modal.js";
import { getAuthToken } from "../src/shared/api-client.js";

function mountDashboardAuthModalDom(): void {
  const html = readFileSync(resolve(process.cwd(), "dashboard/index.html"), "utf8");
  const parsed = new DOMParser().parseFromString(html, "text/html");
  const overlay = parsed.getElementById("auth-overlay");
  if (!overlay) {
    throw new Error("Expected #auth-overlay in dashboard/index.html");
  }
  document.body.innerHTML = "";
  document.body.appendChild(overlay);
}

describe("AuthModalController & Dashboard Login Modal", () => {
  beforeEach(() => {
    localStorage.clear();
    sessionStorage.clear();
    mountDashboardAuthModalDom();
    vi.restoreAllMocks();
  });

  it("enforces password-manager-suppression attributes, show/hide toggle, and copy button on #token-input", async () => {
    const input = document.getElementById("token-input") as HTMLInputElement;
    expect(input.type).toBe("password");
    expect(input.getAttribute("autocomplete")).toBe("one-time-code");
    expect(input.getAttribute("spellcheck")).toBe("false");
    expect(input.hasAttribute("data-1p-ignore")).toBe(true);
    expect(input.getAttribute("data-lpignore")).toBe("true");
    expect(input.hasAttribute("data-bwignore")).toBe(true);

    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: { writeText },
    });

    const controller = new AuthModalController({
      verifyStatus: vi.fn().mockResolvedValue({}),
    });
    controller.show();

    const toggleBtn = document.getElementById("token-toggle-vis") as HTMLButtonElement;
    const copyBtn = document.getElementById("token-copy") as HTMLButtonElement;

    input.value = "  deadbeef01234567  ";
    toggleBtn.click();
    expect(input.type).toBe("text");
    expect(toggleBtn.textContent).toBe("Hide");
    expect(toggleBtn.getAttribute("aria-pressed")).toBe("true");

    toggleBtn.click();
    expect(input.type).toBe("password");
    expect(toggleBtn.textContent).toBe("Show");
    expect(toggleBtn.getAttribute("aria-pressed")).toBe("false");

    copyBtn.click();
    await vi.waitFor(() => {
      expect(writeText).toHaveBeenCalledWith("deadbeef01234567");
      expect(copyBtn.textContent).toBe("Copied");
    });
  });

  it("shows explicit 401 validation error inside modal, keeps user input when re-notified, and closes on 200 OK", async () => {
    const fetchMock = vi.fn(async (_input: RequestInfo | URL, init?: RequestInit) => {
      const headers = (init?.headers ?? {}) as Record<string, string>;
      if (headers.Authorization === "Bearer valid-256-bit-token") {
        return new Response(JSON.stringify({ known_peers: 1 }), {
          status: 200,
          headers: { "Content-Type": "application/json" },
        });
      }
      return new Response(
        JSON.stringify({ error: { message: "Incorrect API key provided" } }),
        {
          status: 401,
          headers: { "Content-Type": "application/json" },
        },
      );
    });
    vi.stubGlobal("fetch", fetchMock);

    const onAuthenticated = vi.fn();
    const onAuthStatusChange = vi.fn();
    const controller = new AuthModalController({
      onAuthenticated,
      onAuthStatusChange,
    });
    controller.show();
    expect(controller.isOpen()).toBe(true);

    const input = document.getElementById("token-input") as HTMLInputElement;
    const errorEl = document.getElementById("token-error") as HTMLElement;
    const saveBtn = document.getElementById("token-save") as HTMLButtonElement;

    // Wrong token -> stays open and renders explicit validation error
    input.value = "wrong-token";
    saveBtn.click();
    await vi.waitFor(() => {
      expect(errorEl.hidden).toBe(false);
      expect(errorEl.textContent).toBe(INVALID_TOKEN_MESSAGE);
    });
    expect(controller.isOpen()).toBe(true);
    expect(onAuthStatusChange).toHaveBeenCalledWith(false, "401");
    expect(onAuthenticated).not.toHaveBeenCalled();

    // Background 401 poll while modal is open must NOT wipe typed input or error
    input.value = "valid-256-bit-";
    controller.show();
    expect(input.value).toBe("valid-256-bit-");

    // Valid token -> verifies against /v1/swarm/status?format=json, closes modal on 200 OK
    input.value = "valid-256-bit-token";
    saveBtn.click();
    await vi.waitFor(() => {
      expect(controller.isOpen()).toBe(false);
    });
    expect(errorEl.hidden).toBe(true);
    expect(getAuthToken()).toBe("valid-256-bit-token");
    expect(onAuthStatusChange).toHaveBeenCalledWith(true, "");
    expect(onAuthenticated).toHaveBeenCalledTimes(1);
    expect(fetchMock).toHaveBeenCalledWith(
      "/v1/swarm/status?format=json",
      expect.objectContaining({
        headers: expect.objectContaining({
          Authorization: "Bearer valid-256-bit-token",
        }),
      }),
    );
  });
});
