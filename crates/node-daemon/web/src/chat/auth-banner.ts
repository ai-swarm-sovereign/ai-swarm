import {
  ApiError,
  apiGetModels,
  getAuthToken,
  setAuthToken,
} from "../shared/api-client.js";

export const CHAT_INVALID_TOKEN_MESSAGE =
  "Authentication failed: token does not match the gateway's active API token printed in your terminal.";

export interface ChatAuthBannerOptions {
  verifyToken?: () => Promise<unknown>;
  onAuthenticated?: () => void;
}

export class ChatAuthBannerController {
  private readonly bannerEl: HTMLElement | null;
  private readonly messageEl: HTMLElement | null;
  private readonly inputEl: HTMLInputElement | null;
  private readonly toggleVisBtn: HTMLButtonElement | null;
  private readonly saveBtn: HTMLButtonElement | null;
  private readonly clearBtn: HTMLButtonElement | null;
  private readonly dismissBtn: HTMLButtonElement | null;
  private readonly errorEl: HTMLElement | null;
  private readonly openBtn: HTMLButtonElement | null;
  private readonly verifyToken: () => Promise<unknown>;
  private readonly onAuthenticated?: () => void;
  private verifying = false;

  constructor(options: ChatAuthBannerOptions = {}) {
    this.bannerEl = document.getElementById("chat-auth-banner");
    this.messageEl = document.getElementById("chat-auth-message");
    this.inputEl = document.getElementById("chat-token-input") as HTMLInputElement | null;
    this.toggleVisBtn = document.getElementById("chat-token-toggle-vis") as HTMLButtonElement | null;
    this.saveBtn = document.getElementById("chat-token-save") as HTMLButtonElement | null;
    this.clearBtn = document.getElementById("chat-token-clear") as HTMLButtonElement | null;
    this.dismissBtn = document.getElementById("chat-token-dismiss") as HTMLButtonElement | null;
    this.errorEl = document.getElementById("chat-token-error");
    this.openBtn = document.getElementById("chat-token-btn") as HTMLButtonElement | null;
    this.verifyToken = options.verifyToken ?? (() => apiGetModels());
    this.onAuthenticated = options.onAuthenticated;
    this.bindEvents();
  }

  public initOnBoot(): void {
    this.syncOpenButtonLabel();
    this.syncClearButton();
    if (!getAuthToken()) {
      this.show(
        "Enter your gateway API token (HARMONY_API_KEY) to authenticate chat, RAG, and research requests.",
        false,
      );
    } else {
      this.hide();
    }
  }

  public isVisible(): boolean {
    return Boolean(this.bannerEl && !this.bannerEl.hidden);
  }

  public show(promptMessage?: string, focusInput = true): void {
    if (!this.bannerEl) return;
    const wasVisible = this.isVisible();
    this.bannerEl.hidden = false;
    if (this.messageEl && promptMessage) {
      this.messageEl.textContent = promptMessage;
    }
    if (!wasVisible && this.inputEl) {
      this.inputEl.type = "password";
      this.syncToggleButton();
      this.inputEl.value = getAuthToken();
      if (focusInput) {
        this.inputEl.focus();
      }
    }
    this.syncClearButton();
    this.syncOpenButtonLabel();
  }

  public hide(): void {
    if (!this.bannerEl) return;
    this.bannerEl.hidden = true;
    if (this.inputEl) {
      this.inputEl.type = "password";
      this.syncToggleButton();
    }
    this.clearError();
    this.syncOpenButtonLabel();
  }

  public confirmAuthNotRequired(): void {
    if (!getAuthToken() && this.isVisible()) {
      this.hide();
    }
  }

  public handleUnauthorized(serverMessage?: string, focusInput = false): void {
    const clean = serverMessage?.trim();
    const detail = clean
      ? `API token required (${clean}). Paste your gateway bearer token below.`
      : "API token required. Paste your gateway bearer token below.";
    this.show(detail, focusInput);
    if (getAuthToken()) {
      this.showError(CHAT_INVALID_TOKEN_MESSAGE);
    }
    if (focusInput && this.inputEl) {
      this.inputEl.focus();
    }
    this.syncOpenButtonLabel();
  }

  public toggleVisibility(): void {
    if (!this.inputEl) return;
    this.inputEl.type = this.inputEl.type === "password" ? "text" : "password";
    this.syncToggleButton();
  }

  public clearToken(): void {
    setAuthToken("");
    if (this.inputEl) {
      this.inputEl.value = "";
      this.inputEl.focus();
    }
    this.clearError();
    this.syncClearButton();
    this.syncOpenButtonLabel();
  }

  public async saveToken(): Promise<boolean> {
    if (this.verifying || !this.inputEl || !this.saveBtn) return false;
    const candidate = this.inputEl.value.trim();
    if (!candidate) {
      this.showError("Please paste the API token printed in your gateway terminal.");
      this.inputEl.focus();
      return false;
    }

    this.verifying = true;
    this.saveBtn.disabled = true;
    this.saveBtn.textContent = "Verifying...";
    this.clearError();
    setAuthToken(candidate);
    this.syncClearButton();
    this.syncOpenButtonLabel();

    try {
      await this.verifyToken();
      this.clearError();
      this.hide();
      this.onAuthenticated?.();
      return true;
    } catch (err) {
      if (err instanceof ApiError && err.status === 401) {
        this.showError(CHAT_INVALID_TOKEN_MESSAGE);
      } else {
        const msg = err instanceof Error ? err.message : String(err);
        this.showError(`Failed to verify token: ${msg}`);
      }
      this.inputEl.focus();
      return false;
    } finally {
      this.verifying = false;
      this.saveBtn.disabled = false;
      this.saveBtn.textContent = "Save Token";
    }
  }

  private showError(message: string): void {
    if (!this.errorEl) return;
    this.errorEl.textContent = message;
    this.errorEl.hidden = false;
  }

  private clearError(): void {
    if (!this.errorEl) return;
    this.errorEl.textContent = "";
    this.errorEl.hidden = true;
  }

  private syncToggleButton(): void {
    if (!this.inputEl || !this.toggleVisBtn) return;
    const isVisible = this.inputEl.type === "text";
    this.toggleVisBtn.textContent = isVisible ? "Hide" : "Show";
    this.toggleVisBtn.setAttribute("aria-label", isVisible ? "Hide token" : "Show token");
    this.toggleVisBtn.setAttribute("aria-pressed", isVisible ? "true" : "false");
  }

  private syncClearButton(): void {
    if (!this.clearBtn) return;
    const hasStored = Boolean(getAuthToken());
    const hasDraft = Boolean(this.inputEl?.value.trim());
    this.clearBtn.disabled = !hasStored && !hasDraft;
  }

  private syncOpenButtonLabel(): void {
    if (!this.openBtn) return;
    this.openBtn.textContent = getAuthToken() ? "API Token ✓" : "API Token";
  }

  private bindEvents(): void {
    this.openBtn?.addEventListener("click", () => {
      if (this.isVisible()) this.hide();
      else this.show(undefined, true);
    });
    this.saveBtn?.addEventListener("click", () => {
      void this.saveToken();
    });
    this.clearBtn?.addEventListener("click", () => {
      this.clearToken();
    });
    this.dismissBtn?.addEventListener("click", () => {
      this.hide();
    });
    this.toggleVisBtn?.addEventListener("click", () => {
      this.toggleVisibility();
    });
    this.inputEl?.addEventListener("input", () => {
      this.clearError();
      this.syncClearButton();
    });
    this.inputEl?.addEventListener("keydown", (e) => {
      if (e.key === "Enter") {
        e.preventDefault();
        void this.saveToken();
      }
    });
  }
}
