import {
  ApiError,
  apiGetStatus,
  getAuthToken,
  mustGetElementById,
  setAuthToken,
} from "../shared/api-client.js";

export const INVALID_TOKEN_MESSAGE =
  "Authentication failed: token does not match the gateway's active API token printed in your terminal.";

export interface AuthModalOptions {
  verifyStatus?: () => Promise<unknown>;
  onAuthenticated?: () => void;
  onAuthStatusChange?: (live: boolean, detail: string) => void;
}

export class AuthModalController {
  private readonly overlayEl: HTMLElement;
  private readonly inputEl: HTMLInputElement;
  private readonly toggleVisBtn: HTMLButtonElement;
  private readonly copyBtn: HTMLButtonElement;
  private readonly errorEl: HTMLElement;
  private readonly saveBtn: HTMLButtonElement;
  private readonly cancelBtn: HTMLButtonElement;
  private readonly verifyStatus: () => Promise<unknown>;
  private readonly onAuthenticated?: () => void;
  private readonly onAuthStatusChange?: (live: boolean, detail: string) => void;
  private verifying = false;

  constructor(options: AuthModalOptions = {}) {
    this.overlayEl = mustGetElementById("auth-overlay");
    this.inputEl = mustGetElementById<HTMLInputElement>("token-input");
    this.toggleVisBtn = mustGetElementById<HTMLButtonElement>("token-toggle-vis");
    this.copyBtn = mustGetElementById<HTMLButtonElement>("token-copy");
    this.errorEl = mustGetElementById("token-error");
    this.saveBtn = mustGetElementById<HTMLButtonElement>("token-save");
    this.cancelBtn = mustGetElementById<HTMLButtonElement>("token-cancel");
    this.verifyStatus = options.verifyStatus ?? (() => apiGetStatus());
    this.onAuthenticated = options.onAuthenticated;
    this.onAuthStatusChange = options.onAuthStatusChange;
    this.bindEvents();
  }

  public isOpen(): boolean {
    return this.overlayEl.classList.contains("show");
  }

  public show(): void {
    const wasOpen = this.isOpen();
    this.overlayEl.classList.add("show");
    this.overlayEl.setAttribute("aria-hidden", "false");
    if (!wasOpen) {
      this.inputEl.type = "password";
      this.syncToggleButton();
      this.inputEl.value = getAuthToken();
      this.clearError();
      this.inputEl.focus();
    }
  }

  public hide(): void {
    this.overlayEl.classList.remove("show");
    this.overlayEl.setAttribute("aria-hidden", "true");
    this.inputEl.type = "password";
    this.syncToggleButton();
    this.clearError();
  }

  public toggleVisibility(): void {
    const showPlain = this.inputEl.type === "password";
    this.inputEl.type = showPlain ? "text" : "password";
    this.syncToggleButton();
  }

  public async copyToken(): Promise<void> {
    const value = this.inputEl.value.trim();
    if (!value) {
      this.showError("Nothing to copy: paste or enter a token first.");
      return;
    }
    if (navigator.clipboard && typeof navigator.clipboard.writeText === "function") {
      try {
        await navigator.clipboard.writeText(value);
        this.copyBtn.textContent = "Copied";
        setTimeout(() => {
          this.copyBtn.textContent = "Copy";
        }, 1200);
      } catch {
        this.showError("Clipboard copy is unavailable in this browser context.");
      }
    }
  }

  public async saveToken(): Promise<boolean> {
    if (this.verifying) return false;
    const candidate = this.inputEl.value.trim();
    if (!candidate) {
      this.showError("Please enter the API token printed in your terminal.");
      this.inputEl.focus();
      return false;
    }

    this.verifying = true;
    this.saveBtn.disabled = true;
    this.saveBtn.textContent = "Verifying...";
    this.clearError();
    setAuthToken(candidate);

    try {
      await this.verifyStatus();
      this.clearError();
      this.hide();
      this.onAuthStatusChange?.(true, "");
      this.onAuthenticated?.();
      return true;
    } catch (err) {
      if (err instanceof ApiError && err.status === 401) {
        this.showError(INVALID_TOKEN_MESSAGE);
        this.onAuthStatusChange?.(false, "401");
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
    this.errorEl.textContent = message;
    this.errorEl.hidden = false;
  }

  private clearError(): void {
    this.errorEl.textContent = "";
    this.errorEl.hidden = true;
  }

  private syncToggleButton(): void {
    const isVisible = this.inputEl.type === "text";
    this.toggleVisBtn.textContent = isVisible ? "Hide" : "Show";
    this.toggleVisBtn.setAttribute("aria-label", isVisible ? "Hide token" : "Show token");
    this.toggleVisBtn.setAttribute("aria-pressed", isVisible ? "true" : "false");
  }

  private bindEvents(): void {
    this.saveBtn.addEventListener("click", () => {
      void this.saveToken();
    });
    this.cancelBtn.addEventListener("click", () => this.hide());
    this.toggleVisBtn.addEventListener("click", () => this.toggleVisibility());
    this.copyBtn.addEventListener("click", () => {
      void this.copyToken();
    });
    this.overlayEl.addEventListener("click", (e) => {
      if (e.target === this.overlayEl) this.hide();
    });
    this.inputEl.addEventListener("input", () => {
      if (!this.errorEl.hidden) this.clearError();
    });
    this.inputEl.addEventListener("keydown", (e) => {
      if (e.key === "Enter") {
        e.preventDefault();
        void this.saveToken();
      }
    });
  }
}
