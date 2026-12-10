"use client";

// Справка „OSS доставки“ — регистърът на OSS доставките с филтри, групиране,
// карти, подтаблици (справки-декларации, ДДС по 4534, движение по 4534) и експорт.

import { useCallback, useEffect, useState } from "react";
import { api, downloadFile } from "../../lib/api";
import { useI18n } from "../../components/I18nProvider";

interface Row {
  label: string;
  currency: string;
  count: number;
  base_fx: string;
  vat_fx: string;
  gross_fx: string;
  fx_rate: string;
  rate_note: string;
  base_eur: string;
  vat_eur: string;
  gross_eur: string;
}

interface Sum {
  base_eur: string;
  vat_eur: string;
  gross_eur: string;
  count: number;
}

interface Data {
  from: string;
  to: string;
  group: string;
  rows: Row[];
  totals: Sum;
  by_source: { reports: Sum; invoices: Sum; corrections: Sum };
  currencies: { currency: string; base_fx: string; vat_fx: string; base_eur: string; vat_eur: string }[];
  quarters: { label: string; deadline: string; state: string; total_payable: string; submitted_at: string; incoming_number: string }[];
  vat_by_country: { quarter: string; country: string; country_name: string; charged: string; reduced: string; net: string; declared: string; difference: string; note: string }[];
  account_movement: { opening: string; oss_net: string; other_debit: string; other_credit: string; closing: string };
  warnings: string[];
  truncated: boolean;
  note: string;
}

export function OssDeliveries({ from, to }: { from: string; to: string }) {
  const { t } = useI18n();
  const [data, setData] = useState<Data | null>(null);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState("");
  const [group, setGroup] = useState("country");
  const [country, setCountry] = useState("");
  const [supply, setSupply] = useState("");
  const [rateKind, setRateKind] = useState("");
  const [source, setSource] = useState("all");
  const [corrections, setCorrections] = useState("with");

  const params = useCallback(() => {
    const p = new URLSearchParams({ from, to, group });
    if (country) p.set("country", country);
    if (supply) p.set("supply", supply);
    if (rateKind) p.set("rate_kind", rateKind);
    if (source !== "all") p.set("source", source);
    if (corrections !== "with") p.set("corrections", corrections);
    return p.toString();
  }, [from, to, group, country, supply, rateKind, source, corrections]);

  const load = useCallback(async () => {
    setError("");
    try {
      setData(await api.get<Data>(`/v1/oss/deliveries?${params()}`));
    } catch (e) {
      setData(null);
      setError(e instanceof Error ? e.message : String(e));
    }
  }, [params]);

  useEffect(() => {
    void load();
  }, [load]);

  const exportAs = async (fmt: "pdf" | "xlsx") => {
    setBusy(fmt);
    setError("");
    try {
      await downloadFile(`/v1/reports/export?kind=oss_deliveries&${params()}&format=${fmt}&bg=1`, `oss-dostavki-${from}-${to}.${fmt}`);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy("");
    }
  };

  return (
    <div className="card content">
      <h2 style={{ margin: "0 0 8px" }}>{t("oss.deliveries_title")}</h2>
      <div style={{ display: "flex", gap: 8, flexWrap: "wrap", marginBottom: 12 }}>
        <select className="select" style={{ maxWidth: 230 }} value={group} onChange={(e) => setGroup(e.target.value)}>
          <option value="country">{t("oss.group_country")}</option>
          <option value="country_kind_rate">{t("oss.group_country_kind_rate")}</option>
          <option value="month">{t("oss.group_month")}</option>
          <option value="document">{t("oss.group_document")}</option>
          <option value="line">{t("oss.group_line")}</option>
        </select>
        <input className="input" style={{ maxWidth: 110 }} placeholder={t("oss.country")} value={country} onChange={(e) => setCountry(e.target.value.toUpperCase())} />
        <select className="select" style={{ maxWidth: 140 }} value={supply} onChange={(e) => setSupply(e.target.value)}>
          <option value="">{t("oss.supply")}</option>
          <option value="goods">{t("oss.goods")}</option>
          <option value="services">{t("oss.services")}</option>
        </select>
        <select className="select" style={{ maxWidth: 150 }} value={rateKind} onChange={(e) => setRateKind(e.target.value)}>
          <option value="">{t("oss.rate_kind")}</option>
          <option value="standard">{t("oss.standard")}</option>
          <option value="reduced">{t("oss.reduced_amount")}</option>
        </select>
        <select className="select" style={{ maxWidth: 190 }} value={source} onChange={(e) => setSource(e.target.value)}>
          <option value="all">{t("oss.source_all")}</option>
          <option value="reports">{t("oss.source_reports")}</option>
          <option value="invoices">{t("oss.source_invoices")}</option>
        </select>
        <select className="select" style={{ maxWidth: 180 }} value={corrections} onChange={(e) => setCorrections(e.target.value)}>
          <option value="with">{t("oss.corr_with")}</option>
          <option value="without">{t("oss.corr_without")}</option>
          <option value="only">{t("oss.corr_only")}</option>
        </select>
        <button type="button" className="btn btn-sm" onClick={() => window.print()}>{t("reports.print")}</button>
        <button type="button" className="btn btn-sm" disabled={!!busy} onClick={() => void exportAs("xlsx")}>XLSX</button>
        <button type="button" className="btn btn-sm" disabled={!!busy} onClick={() => void exportAs("pdf")}>PDF</button>
      </div>
      {error && <div className="error-text">{error}</div>}
      {data && (
        <>
          <div style={{ display: "flex", gap: 12, flexWrap: "wrap", marginBottom: 12 }}>
            <div className="card content" style={{ minWidth: 220 }}>
              <strong>{t("oss.card_vat")}</strong>
              <p className="muted" style={{ margin: "4px 0" }}>{t("oss.base")}: {data.totals.base_eur}</p>
              <p className="muted" style={{ margin: "4px 0" }}>{t("oss.vat")}: {data.totals.vat_eur}</p>
              <p style={{ margin: "4px 0" }}>{t("oss.gross")}: {data.totals.gross_eur} EUR</p>
            </div>
            <div className="card content" style={{ minWidth: 220 }}>
              <strong>{t("oss.card_source")}</strong>
              <p className="muted" style={{ margin: "4px 0" }}>{t("oss.source_reports")}: {data.by_source.reports.count} · {data.by_source.reports.vat_eur} EUR</p>
              <p className="muted" style={{ margin: "4px 0" }}>{t("oss.source_invoices")}: {data.by_source.invoices.count} · {data.by_source.invoices.vat_eur} EUR</p>
              <p className="muted" style={{ margin: "4px 0" }}>{t("oss.corr_only")}: {data.by_source.corrections.count} · {data.by_source.corrections.vat_eur} EUR</p>
            </div>
            <div className="card content" style={{ minWidth: 220 }}>
              <strong>{t("oss.currencies")}</strong>
              {data.currencies.map((c) => (
                <p key={c.currency} className="muted" style={{ margin: "4px 0" }}>
                  {c.currency}: {c.base_fx} / {c.vat_fx} → {c.base_eur} / {c.vat_eur} EUR
                </p>
              ))}
            </div>
          </div>
          <div className="table-wrap">
            <table className="table">
              <thead>
                <tr>
                  <th>{t("oss.group")}</th>
                  <th>{t("oss.currency")}</th>
                  <th className="num">{t("oss.base_fx")}</th>
                  <th className="num">{t("oss.vat_fx")}</th>
                  <th className="num">{t("oss.gross_fx")}</th>
                  <th className="num">{t("oss.fx")}</th>
                  <th className="num">{t("oss.base")}</th>
                  <th className="num">{t("oss.vat")}</th>
                  <th className="num">{t("oss.gross")} (EUR)</th>
                </tr>
              </thead>
              <tbody>
                {data.rows.length === 0 && <tr><td colSpan={9} className="muted">{t("common.empty")}</td></tr>}
                {data.rows.map((r, i) => (
                  <tr key={i}>
                    <td>{r.label}</td>
                    <td>{r.currency}</td>
                    <td className="num">{r.base_fx}</td>
                    <td className="num">{r.vat_fx}</td>
                    <td className="num">{r.gross_fx}</td>
                    <td className="num">{r.fx_rate}{r.rate_note ? <div className="muted" style={{ fontSize: 11 }}>{r.rate_note}</div> : null}</td>
                    <td className="num">{r.base_eur}</td>
                    <td className="num">{r.vat_eur}</td>
                    <td className="num">{r.gross_eur}</td>
                  </tr>
                ))}
                <tr>
                  <td colSpan={6}><strong>{t("oss.totals")}</strong></td>
                  <td className="num"><strong>{data.totals.base_eur}</strong></td>
                  <td className="num"><strong>{data.totals.vat_eur}</strong></td>
                  <td className="num"><strong>{data.totals.gross_eur}</strong></td>
                </tr>
              </tbody>
            </table>
          </div>
          <p className="muted" style={{ fontSize: 12 }}>{data.note}</p>
          {data.truncated && <p className="error-text">{t("oss.truncated")}</p>}

          <h3 className="section-title" style={{ marginTop: 16 }}>{t("oss.quarters_title")}</h3>
          <table className="table">
            <thead>
              <tr>
                <th>{t("oss.quarter")}</th>
                <th>{t("oss.deadline")}</th>
                <th>{t("oss.status")}</th>
                <th className="num">{t("oss.part5")}</th>
                <th>{t("oss.return_submitted")}</th>
                <th>{t("oss.incoming_number")}</th>
              </tr>
            </thead>
            <tbody>
              {data.quarters.length === 0 && <tr><td colSpan={6} className="muted">{t("common.empty")}</td></tr>}
              {data.quarters.map((q) => (
                <tr key={q.label}>
                  <td>{q.label}</td>
                  <td>{q.deadline}</td>
                  <td>{q.state}</td>
                  <td className="num">{q.total_payable}</td>
                  <td>{q.submitted_at}</td>
                  <td>{q.incoming_number}</td>
                </tr>
              ))}
            </tbody>
          </table>

          <h3 className="section-title" style={{ marginTop: 16 }}>{t("oss.vat4534_title")}</h3>
          <table className="table">
            <thead>
              <tr>
                <th>{t("oss.quarter")}</th>
                <th>{t("oss.country")}</th>
                <th className="num">{t("oss.charged")}</th>
                <th className="num">{t("oss.reduced_amount")}</th>
                <th className="num">{t("oss.net")}</th>
                <th className="num">{t("oss.declared4")}</th>
                <th className="num">{t("oss.difference")}</th>
                <th>{t("oss.note")}</th>
              </tr>
            </thead>
            <tbody>
              {data.vat_by_country.length === 0 && <tr><td colSpan={8} className="muted">{t("common.empty")}</td></tr>}
              {data.vat_by_country.map((r, i) => (
                <tr key={i}>
                  <td>{r.quarter}</td>
                  <td>{r.country} — {r.country_name}</td>
                  <td className="num">{r.charged}</td>
                  <td className="num">{r.reduced}</td>
                  <td className="num">{r.net}</td>
                  <td className="num">{r.declared}</td>
                  <td className="num">{r.difference}</td>
                  <td className="muted">{r.note}</td>
                </tr>
              ))}
            </tbody>
          </table>

          <h3 className="section-title" style={{ marginTop: 16 }}>{t("oss.movement_title")}</h3>
          <p className="muted">
            {t("oss.opening")}: {data.account_movement.opening} · {t("oss.oss_net")}: {data.account_movement.oss_net} · {t("oss.other_debit")}: {data.account_movement.other_debit} · {t("oss.other_credit")}: {data.account_movement.other_credit} · <strong>{t("oss.closing")}: {data.account_movement.closing}</strong>
          </p>
          {data.warnings.length > 0 && (
            <div className="error-text" style={{ marginTop: 12 }}>
              {data.warnings.map((w, i) => <div key={i}>{w}</div>)}
            </div>
          )}
        </>
      )}
    </div>
  );
}