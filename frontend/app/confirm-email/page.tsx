"use client";

import { FormEvent, Suspense, useState } from "react";
import Link from "next/link";
import { useSearchParams } from "next/navigation";
import { useI18n } from "../../components/I18nProvider";
import { api } from "../../lib/api";

function ConfirmInner() {
  const { t } = useI18n();
  const params = useSearchParams();
  const token = params.get("token") || "";
  const [msg, setMsg] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);

  // Изричен бутон, не автоматичен POST — скенерите на поща отварят линка.
  const submit = async (e: FormEvent) => {
    e.preventDefault();
    setError("");
    setBusy(true);
    try {
      const r = await api.post<{ message?: string }>("/v1/auth/confirm-email", { token });
      setMsg(r.message || t("confirm.ok"));
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="login-wrap">
      <form className="card login-card" onSubmit={submit}>
        <h1 className="login-title">{t("confirm.title")}</h1>
        <p className="muted" style={{ marginTop: 0 }}>{t("confirm.hint")}</p>
        {!token && <p className="error-text">{t("confirm.no_token")}</p>}
        {error && <div className="error-text">{error}</div>}
        {msg && <div className="muted">{msg}</div>}
        <div className="form-actions">
          <button className="btn btn-primary" disabled={busy || !token || !!msg}>
            {t("confirm.submit")}
          </button>
        </div>
        <p className="muted login-links">
          <Link href="/login">{t("login.title")}</Link>
        </p>
      </form>
    </div>
  );
}

export default function ConfirmEmailPage() {
  return (
    <Suspense>
      <ConfirmInner />
    </Suspense>
  );
}
