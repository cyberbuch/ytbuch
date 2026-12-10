"use client";

// Тримесечна OSS справка-декларация (чл.159 ЗДДС): части 2А/2Б/3/4/5,
// замразяване на числата, отбелязване като подадена и PDF.

import { useCallback, useEffect, useState } from "react";
import { api, downloadFile } from "../lib/api";
import { useI18n } from "./I18nProvider";

interface Row {
  country: string;
  country_name: string;
  supply_kind: string;
  part: string;
  base_eur: string;
  vat_eur: string;
  fx_rate: string;
  rate_date: string;
}

interface ReturnData {
  label: string;
  quarter_end: string;
  rows: Row[];
  part2a: Row[];
  part2b: Row[];
  part3: Row[];
  balances: { country: string; country_name: string; vat_eur: string }[];
  total_payable: string;
}

interface Status {
  year: number;
  quarter: number;
  label: string;
  enabled: boolean;
  current: ReturnData;
  saved: { status: string; data: ReturnData; total_payable: string; submitted_at: string; incoming_number: string } | null;
  stale: boolean;
  submitted: boolean;
  deadline: string;
  reminder: string;
}

function currentQuarter(): { year: number; quarter: number } {
  const d = new Date();
  return { year: d.getFullYear(), quarter: Math.floor(d.getMonth() / 3) + 1 };
}

export function OssReturnPanel() {
  const { t } = useI18n();
  const init = currentQuarter();
  const [year, setYear] = useState(init.year);
  const [quarter, setQuarter] = useState(init.quarter);
  const [st, setSt] = useState<Status | null>(null);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [submittedAt, setSubmittedAt] = useState("");
  const [incoming, setIncoming] = useState("");

  const load = useCallback(async (y: number, q: number) => {
    setError("");
    try {
      setSt(await api.get<Status>(`/v1/oss/returns?year=${y}&quarter=${q}`));
    } catch (e) {
      setSt(null);
      setError(e instanceof Error ? e.message : String(e));
    }
  }, []);

  useEffect(() => {
    void load(year, quarter);
  }, [year, quarter, load]);

  const act = async (fn: () => Promise<unknown>) => {
    setBusy(true);
    setError("");
    try {
      await fn();
      await load(year, quarter);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const data = st?.saved && !st.stale ? st.saved.data : st?.current;
  const stateLabel = !st?.saved
    ? t("oss.return_none")
    : st.submitted
      ? t("oss.return_submitted")
      : st.stale
        ? t("oss.return_stale")
        : t("oss.return_final");

  const partTable = (title: string, rows: Row[] | undefined) => (
    <>
      <h4 className="section-title" style={{ marginTop: 14 }}>{title}</h4>
      <table className="table">
        <thead>
          <tr>
            <th>{t("oss.country")}</th>
            <th className="num">{t("oss.base")}</th>
            <th className="num">{t("oss.vat")}</th>
            <th className="num">{t("oss.fx")}</th>
            <th>{t("oss.rate_date")}</th>
          </tr>
        </thead>
        <tbody>
          {(rows ?? []).length === 0 && (
            <tr><td colSpan={5} className="muted">{t("oss.no_supplies")}</td></tr>
          )}
          {(rows ?? []).map((r, i) => (
            <tr key={i}>
              <td>{r.country} — {r.country_name}</td>
              <td className="num">{r.base_eur}</td>
              <td className="num">{r.vat_eur}</td>
              <td className="num">{r.fx_rate}</td>
              <td>{r.rate_date}</td>
            </tr>
          ))}
        </tbody>
      </table>
    </>
  );

  return (
    <div className="card content" style={{ marginTop: 16 }}>
      <h3 className="section-title">{t("oss.return_title")}</h3>
      <div style={{ display: "flex", gap: 10, alignItems: "center", flexWrap: "wrap", marginBottom: 10 }}>
        <input className="input" type="number" style={{ maxWidth: 110 }} value={year} onChange={(e) => setYear(Number(e.target.value) || init.year)} />
        <select className="select" style={{ maxWidth: 130 }} value={quarter} onChange={(e) => setQuarter(Number(e.target.value))}>
          {[1, 2, 3, 4].map((q) => <option key={q} value={q}>Q{q}</option>)}
        </select>
        <span className={`badge ${st?.submitted ? "badge-success" : st?.stale ? "badge-danger" : st?.saved ? "badge-success" : "badge-warning"}`}>{stateLabel}</span>
        {st && <span className="muted">{t("oss.deadline")}: {st.deadline}</span>}
      </div>
      {st?.reminder && <div className="card content" style={{ marginBottom: 10, borderColor: "var(--warning, #b8860b)" }}>{st.reminder}</div>}
      {error && <div className="error-text">{error}</div>}
      {st && !st.enabled && <div className="error-text">{t("oss.disabled")}</div>}
      {st && st.enabled && (
        <>
          <div style={{ display: "flex", gap: 8, flexWrap: "wrap", marginBottom: 10 }}>
            <button type="button" className="btn btn-primary" disabled={busy || st.submitted} onClick={() => void act(() => api.post("/v1/oss/returns", { year, quarter }))}>
              {st.saved ? t("oss.return_remake") : t("oss.return_prepare")}
            </button>
            <button type="button" className="btn" disabled={busy || !st.saved || st.stale || st.submitted} onClick={() => void act(() => api.post("/v1/oss/returns/submit", { year, quarter, submitted_at: submittedAt || undefined, incoming_number: incoming }))}>
              {t("oss.return_submit")}
            </button>
            <button type="button" className="btn" disabled={busy || !st.submitted} onClick={() => void act(() => api.post("/v1/oss/returns/unsubmit", { year, quarter }))}>
              {t("oss.return_unsubmit")}
            </button>
            <button type="button" className="btn btn-danger" disabled={busy || !st.saved || st.submitted} onClick={() => void act(() => api.del(`/v1/oss/returns?year=${year}&quarter=${quarter}`))}>
              {t("oss.delete")}
            </button>
            <button type="button" className="btn" onClick={() => void downloadFile(`/v1/oss/returns/print?year=${year}&quarter=${quarter}&format=pdf`, `oss-${year}-Q${quarter}.pdf`)}>
              {t("oss.pdf")}
            </button>
          </div>
          {!st.submitted && (
            <div style={{ display: "flex", gap: 8, flexWrap: "wrap", marginBottom: 10 }}>
              <input className="input" type="date" style={{ maxWidth: 170 }} value={submittedAt} onChange={(e) => setSubmittedAt(e.target.value)} />
              <input className="input" style={{ maxWidth: 200 }} placeholder={t("oss.incoming_number")} value={incoming} onChange={(e) => setIncoming(e.target.value)} />
            </div>
          )}
          {st.submitted && (
            <p className="muted">{t("oss.return_submitted")}: {st.saved?.submitted_at} · {t("oss.incoming_number")}: {st.saved?.incoming_number}</p>
          )}
          {partTable(t("oss.part2a"), data?.part2a)}
          {partTable(t("oss.part2b"), data?.part2b)}
          {partTable(t("oss.part3"), data?.part3)}
          <h4 className="section-title" style={{ marginTop: 14 }}>{t("oss.part4")}</h4>
          <table className="table">
            <thead>
              <tr><th>{t("oss.country")}</th><th className="num">{t("oss.vat")}</th></tr>
            </thead>
            <tbody>
              {(data?.balances ?? []).length === 0 && <tr><td colSpan={2} className="muted">{t("oss.no_supplies")}</td></tr>}
              {(data?.balances ?? []).map((b, i) => (
                <tr key={i}><td>{b.country} — {b.country_name}</td><td className="num">{b.vat_eur}</td></tr>
              ))}
            </tbody>
          </table>
          <p style={{ marginTop: 12 }}>
            <strong>{t("oss.part5")}: {data?.total_payable ?? "0.00"} EUR</strong>
          </p>
          <p className="muted" style={{ fontSize: 12 }}>{t("oss.return_hint")}</p>
        </>
      )}
    </div>
  );
}