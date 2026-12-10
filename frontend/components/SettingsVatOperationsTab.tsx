"use client";

// ДДС операции на фирмата: таблицата с операциите, нова/копие/редакция/изтриване.
// След запис категорията, ставката и кодовете се заключват; OSS операцията —
// още по-строго (само име и сметка на контрагента).

import { useCallback, useEffect, useState } from "react";
import { api, getActiveCompany } from "../lib/api";
import { useI18n } from "./I18nProvider";

interface Operation {
  id: number;
  name: string;
  category: string;
  vat_code: number;
  extra_code: number;
  rate: string;
  counterpart_account_id: number;
  vat_account_id: number;
  protocol_117: number;
  protocol_kind: string;
  protocol_scope: string;
  oss_country: string;
  oss_rate_kind: string;
  oss_supply_kind: string;
  rate_locked: boolean;
  oss: boolean;
}

interface Account {
  id: number;
  number: string;
  name: string;
}

const PURCHASE_LABELS: Record<number, string> = {
  0: "Не влиза в дневник",
  1: "С право на пълен данъчен кредит",
  2: "С право на частичен данъчен кредит",
  3: "Без ДДС",
  4: "Без право на данъчен кредит",
  5: "Придобиване от посредник в тристранна операция",
};

const SALES_LABELS: Record<number, string> = {
  0: "Не влиза в дневник",
  1: "Облагаеми доставки 20%",
  2: "Облагаеми доставки 9%",
  3: "0% по глава трета от ЗДДС",
  4: "ВОД",
  5: "Услуги по чл.21, ал.2 от ЗДДС",
  6: "По чл.69, ал.2 от ЗДДС",
  7: "Дистанционни продажби",
  8: "Освободени доставки",
  9: "Посредник в тристранна операция",
  10: "По чл.140, 146 и 173 от ЗДДС",
};

const EXTRA_LABELS: Record<number, string> = {
  0: "Няма допълнителна операция",
  1: "VIES — ВОД",
  2: "VIES — тристранна операция",
  3: "VIES — чл.21, ал.2",
  20: "чл.163а — част I",
  21: "чл.163а — част II",
  30: "Режим на облагане на маржа",
  31: "Обща туристическа услуга",
  32: "Обща туристическа услуга — извън ЕС",
  33: "OSS режим в Съюза",
};

function emptyOp(): Operation {
  return {
    id: 0,
    name: "",
    category: "supplier",
    vat_code: 1,
    extra_code: 0,
    rate: "20",
    counterpart_account_id: 0,
    vat_account_id: 0,
    protocol_117: 0,
    protocol_kind: "",
    protocol_scope: "Дневник покупки/продажби",
    oss_country: "",
    oss_rate_kind: "standard",
    oss_supply_kind: "goods",
    rate_locked: false,
    oss: false,
  };
}

export function SettingsVatOperationsTab() {
  const { t } = useI18n();
  const [items, setItems] = useState<Operation[]>([]);
  const [accounts, setAccounts] = useState<Account[]>([]);
  const [ossEnabled, setOssEnabled] = useState(false);
  const [kinds, setKinds] = useState<string[]>([]);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [form, setForm] = useState<Operation | null>(null);
  const [isNew, setIsNew] = useState(false);
  const [filter, setFilter] = useState("all");
  const [defaults, setDefaults] = useState<Record<string, number>>({});
  const [companyId, setCompanyId] = useState(0);
  const [massOpen, setMassOpen] = useState(false);
  const [massCp, setMassCp] = useState(0);
  const [massVat, setMassVat] = useState(0);
  const [massCategory, setMassCategory] = useState("all");
  const [companies, setCompanies] = useState<{ id: number; name: string }[]>([]);
  const [copyFrom, setCopyFrom] = useState(0);
  const [copyNote, setCopyNote] = useState("");

  const load = useCallback(async () => {
    setError("");
    try {
      const [ops, acc] = await Promise.all([
        api.get<{ items: Operation[]; protocol_kinds: string[]; oss_enabled: boolean }>("/v1/vat-operations"),
        api.get<{ items: Account[] }>("/v1/accounts?limit=1000"),
      ]);
      setItems(ops.items);
      setKinds(ops.protocol_kinds);
      setOssEnabled(ops.oss_enabled);
      setAccounts(acc.items);
      const cs = await api.get<{ items: { id: number; name: string }[] }>("/v1/companies");
      setCompanies(cs.items);
      const co = await getActiveCompany();
      const cid = Number((co as { id?: number }).id || 0);
      setCompanyId(cid);
      if (cid > 0) {
        const full = await api.get<{ settings?: string }>(`/v1/companies/${cid}`);
        try {
          const parsed = JSON.parse(full.settings || "{}") as Record<string, unknown>;
          const d = parsed.vat_operation_defaults;
          if (d && typeof d === "object") {
            const out: Record<string, number> = {};
            for (const [k, v] of Object.entries(d as Record<string, unknown>)) out[k] = Number(v) || 0;
            setDefaults(out);
          }
        } catch {
          setDefaults({});
        }
      }
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const act = async (fn: () => Promise<unknown>) => {
    setBusy(true);
    setError("");
    try {
      await fn();
      setForm(null);
      await load();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const accLabel = (id: number) => {
    const a = accounts.find((x) => x.id === id);
    return a ? `${a.number} ${a.name}` : "—";
  };

  const codeLabel = (o: Operation) => (o.category === "supplier" ? PURCHASE_LABELS : SALES_LABELS)[o.vat_code] ?? String(o.vat_code);
  const shown = items.filter((o) => filter === "all" || o.category === filter);
  const locked = form !== null && !isNew;
  const ossLocked = locked && form?.oss;

  const save = () => {
    if (!form) return;
    const body: Record<string, unknown> = {
      name: form.name,
      category: form.category,
      vat_code: form.vat_code,
      extra_code: form.extra_code,
      rate: form.rate,
      counterpart_account_id: form.counterpart_account_id,
      vat_account_id: form.vat_account_id,
      protocol_117: form.protocol_117,
      protocol_kind: form.protocol_kind,
      protocol_scope: form.protocol_scope,
      oss_country: form.oss_country,
      oss_rate_kind: form.oss_rate_kind,
      oss_supply_kind: form.oss_supply_kind,
    };
    void act(() => (isNew ? api.post("/v1/vat-operations", body) : api.patch(`/v1/vat-operations/${form.id}`, body)));
  };

  return (
    <div className="card card-pad">
      <h3 className="section-title">{t("settings.tab.vat_operations")}</h3>
      <p className="muted" style={{ fontSize: 12 }}>{t("settings.vat_operations_hint")}</p>
      {error && <div className="error-text">{error}</div>}
      {copyNote && <div className="muted" style={{ marginBottom: 8 }}>{copyNote}</div>}
      <div style={{ display: "flex", gap: 8, flexWrap: "wrap", margin: "10px 0" }}>
        <button type="button" className="btn btn-primary" onClick={() => { setForm(emptyOp()); setIsNew(true); }}>{t("settings.vat_op_new")}</button>
        <button type="button" className="btn" onClick={() => setMassOpen(!massOpen)}>{t("settings.vat_op_mass")}</button>
        <select className="select" style={{ maxWidth: 220 }} value={copyFrom} onChange={(e) => setCopyFrom(Number(e.target.value))}>
          <option value={0}>{t("settings.vat_op_copy_from")}</option>
          {companies.filter((c) => c.id !== companyId).map((c) => <option key={c.id} value={c.id}>{c.name}</option>)}
        </select>
        <button
          type="button"
          className="btn"
          disabled={busy || copyFrom <= 0}
          onClick={() => void act(async () => {
            const r = await api.post<{ copied: number; skipped: number; missing_accounts: string[] }>("/v1/vat-operations/copy-from", { source_company_id: copyFrom });
            setCopyNote(
              `${t("settings.vat_op_copied")}: ${r.copied} · ${t("settings.vat_op_skipped")}: ${r.skipped}` +
              (r.missing_accounts.length ? ` · ${t("settings.vat_op_missing")}: ${r.missing_accounts.join("; ")}` : "")
            );
          })}
        >
          {t("settings.vat_op_copy_apply")}
        </button>
        {(["all", "supplier", "customer"] as const).map((f) => (
          <button key={f} type="button" className={`btn btn-sm${filter === f ? " btn-primary" : ""}`} onClick={() => setFilter(f)}>
            {f === "all" ? t("common.all") : f === "supplier" ? t("settings.vat_op_supplier") : t("settings.vat_op_customer")}
          </button>
        ))}
      </div>

      <div className="form-grid" style={{ marginBottom: 12 }}>
        {["20", "9", "0"].map((r) => (
          <div className="field" key={r}>
            <label className="label">{t("settings.vat_op_default")} ({r}%)</label>
            <select
              className="select"
              value={defaults[r] ?? 0}
              onChange={(e) => setDefaults({ ...defaults, [r]: Number(e.target.value) })}
            >
              <option value={0}>—</option>
              {items.filter((o) => o.rate === r || Number(o.rate) === Number(r)).map((o) => (
                <option key={o.id} value={o.id}>{o.name}</option>
              ))}
            </select>
          </div>
        ))}
        <div className="field" style={{ alignSelf: "end" }}>
          <button
            type="button"
            className="btn"
            disabled={busy || companyId <= 0}
            onClick={() => void act(async () => {
              const full = await api.get<{ settings?: string }>(`/v1/companies/${companyId}`);
              let obj: Record<string, unknown> = {};
              try {
                const parsed = JSON.parse(full.settings || "{}") as unknown;
                if (parsed && typeof parsed === "object") obj = parsed as Record<string, unknown>;
              } catch {
                obj = {};
              }
              obj.vat_operation_defaults = defaults;
              await api.patch(`/v1/companies/${companyId}`, { settings: JSON.stringify(obj) });
            })}
          >
            {t("settings.vat_op_save_defaults")}
          </button>
        </div>
      </div>

      {massOpen && (
        <div className="card content" style={{ marginBottom: 12 }}>
          <h4 className="section-title">{t("settings.vat_op_mass")}</h4>
          <p className="muted" style={{ fontSize: 12 }}>{t("settings.vat_op_mass_hint")}</p>
          <div className="form-grid">
            <div className="field">
              <label className="label">{t("settings.vat_op_category")}</label>
              <select className="select" value={massCategory} onChange={(e) => setMassCategory(e.target.value)}>
                <option value="all">{t("common.all")}</option>
                <option value="supplier">{t("settings.vat_op_supplier")}</option>
                <option value="customer">{t("settings.vat_op_customer")}</option>
              </select>
            </div>
            <div className="field">
              <label className="label">{t("settings.vat_op_cp_account")}</label>
              <select className="select" value={massCp} onChange={(e) => setMassCp(Number(e.target.value))}>
                <option value={0}>{t("settings.vat_op_keep")}</option>
                {accounts.filter((a) => /^(401|411|40[3-9]|41[3-9])/.test(a.number)).map((a) => <option key={a.id} value={a.id}>{a.number} {a.name}</option>)}
              </select>
            </div>
            <div className="field">
              <label className="label">{t("settings.vat_op_vat_account")}</label>
              <select className="select" value={massVat} onChange={(e) => setMassVat(Number(e.target.value))}>
                <option value={0}>{t("settings.vat_op_keep")}</option>
                {accounts.filter((a) => /^453/.test(a.number)).map((a) => <option key={a.id} value={a.id}>{a.number} {a.name}</option>)}
              </select>
            </div>
          </div>
          <div style={{ display: "flex", gap: 8, marginTop: 10 }}>
            <button
              type="button"
              className="btn btn-primary"
              disabled={busy || (massCp <= 0 && massVat <= 0)}
              onClick={() => void act(() => api.post("/v1/vat-operations/mass-accounts", {
                counterpart_account_id: massCp || undefined,
                vat_account_id: massVat || undefined,
                category: massCategory === "all" ? undefined : massCategory,
              }))}
            >
              {t("settings.vat_op_mass_apply")}
            </button>
            <button type="button" className="btn" onClick={() => setMassOpen(false)}>{t("common.cancel")}</button>
          </div>
        </div>
      )}

      <div className="table-wrap">
        <table className="table">
          <thead>
            <tr>
              <th>{t("settings.vat_op_name")}</th>
              <th>{t("settings.vat_op_category")}</th>
              <th>{t("settings.vat_op_code")}</th>
              <th>{t("settings.vat_op_extra")}</th>
              <th className="num">{t("settings.vat_op_rate")}</th>
              <th>{t("settings.vat_op_cp_account")}</th>
              <th>{t("settings.vat_op_vat_account")}</th>
              <th>{t("settings.vat_op_protocol")}</th>
              <th>{t("common.actions")}</th>
            </tr>
          </thead>
          <tbody>
            {shown.length === 0 && <tr><td colSpan={9} className="muted">{t("common.empty")}</td></tr>}
            {shown.map((o) => (
              <tr key={o.id}>
                <td>{o.name}{o.oss ? ` · OSS ${o.oss_country}` : ""}</td>
                <td>{o.category === "supplier" ? t("settings.vat_op_supplier") : t("settings.vat_op_customer")}</td>
                <td>{o.vat_code} — {codeLabel(o)}</td>
                <td>{o.extra_code} — {EXTRA_LABELS[o.extra_code] ?? ""}</td>
                <td className="num">{o.rate}%</td>
                <td>{accLabel(o.counterpart_account_id)}</td>
                <td>{o.vat_account_id ? accLabel(o.vat_account_id) : "—"}</td>
                <td>{o.protocol_117 ? o.protocol_kind : "—"}</td>
                <td>
                  <button type="button" className="btn btn-sm" onClick={() => { setForm({ ...o }); setIsNew(false); }}>{t("common.edit")}</button>{" "}
                  <button type="button" className="btn btn-sm" disabled={busy} onClick={() => void act(() => api.post(`/v1/vat-operations/${o.id}/copy`))}>{t("settings.vat_op_copy")}</button>{" "}
                  <button type="button" className="btn btn-sm btn-danger" disabled={busy} onClick={() => { if (window.confirm(t("common.confirmDelete"))) void act(() => api.del(`/v1/vat-operations/${o.id}`)); }}>{t("common.delete")}</button>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>

      {form && (
        <div className="card content" style={{ marginTop: 14 }}>
          <h4 className="section-title">{isNew ? t("settings.vat_op_new") : `${t("common.edit")} — ${form.name}`}</h4>
          {locked && <p className="muted" style={{ fontSize: 12 }}>{ossLocked ? t("settings.vat_op_oss_locked") : t("settings.vat_op_locked")}</p>}
          <div className="form-grid">
            <div className="field" style={{ gridColumn: "1 / -1" }}>
              <label className="label">{t("settings.vat_op_name")} *</label>
              <input className="input" value={form.name} onChange={(e) => setForm({ ...form, name: e.target.value })} />
            </div>
            <div className="field">
              <label className="label">{t("settings.vat_op_category")}</label>
              <select className="select" value={form.category} disabled={locked} onChange={(e) => setForm({ ...form, category: e.target.value, vat_code: e.target.value === "supplier" ? 1 : 1 })}>
                <option value="supplier">{t("settings.vat_op_supplier")}</option>
                <option value="customer">{t("settings.vat_op_customer")}</option>
              </select>
            </div>
            <div className="field">
              <label className="label">{t("settings.vat_op_code")}</label>
              <select
                className="select"
                value={form.vat_code}
                disabled={locked}
                onChange={(e) => {
                  const code = Number(e.target.value);
                  const next: Operation = { ...form, vat_code: code, extra_code: 0 };
                  if (form.category === "supplier" && (code === 1 || code === 2) && (form.vat_code === 1 || form.vat_code === 2) && code !== form.vat_code) {
                    const sibling = items.find((o) => o.category === "supplier" && o.vat_code === code && o.vat_account_id > 0);
                    const byNumber = accounts.find((x) => x.number === (code === 1 ? "4531" : "4537"));
                    const target = sibling?.vat_account_id ?? byNumber?.id ?? 0;
                    if (target > 0) next.vat_account_id = target;
                  }
                  setForm(next);
                }}
              >
                {Object.entries(form.category === "supplier" ? PURCHASE_LABELS : SALES_LABELS).map(([k, v]) => (
                  <option key={k} value={k}>{k} — {v}</option>
                ))}
              </select>
            </div>
            <div className="field">
              <label className="label">{t("settings.vat_op_extra")}</label>
              <select className="select" value={form.extra_code} disabled={locked} onChange={(e) => setForm({ ...form, extra_code: Number(e.target.value) })}>
                {Object.entries(EXTRA_LABELS)
                  .filter(([k]) => (form.category === "supplier" ? [0, 20, 21, 30, 31, 32] : [0, 1, 2, 3, 20, 21, 30, 31, 33]).includes(Number(k)))
                  .filter(([k]) => Number(k) !== 33 || ossEnabled)
                  .map(([k, v]) => <option key={k} value={k}>{k} — {v}</option>)}
              </select>
            </div>
            <div className="field">
              <label className="label">{t("settings.vat_op_rate")}</label>
              <input className="input" value={form.rate} disabled={locked || form.rate_locked} onChange={(e) => setForm({ ...form, rate: e.target.value })} />
            </div>
            <div className="field">
              <label className="label">{t("settings.vat_op_cp_account")} *</label>
              <select className="select" value={form.counterpart_account_id} onChange={(e) => setForm({ ...form, counterpart_account_id: Number(e.target.value) })}>
                <option value={0}>—</option>
                {accounts.filter((a) => /^(401|411|40[3-9]|41[3-9])/.test(a.number)).map((a) => <option key={a.id} value={a.id}>{a.number} {a.name}</option>)}
              </select>
            </div>
            <div className="field">
              <label className="label">{t("settings.vat_op_vat_account")}</label>
              <select className="select" value={form.vat_account_id} disabled={ossLocked} onChange={(e) => setForm({ ...form, vat_account_id: Number(e.target.value) })}>
                <option value={0}>—</option>
                {accounts.filter((a) => /^453/.test(a.number)).map((a) => <option key={a.id} value={a.id}>{a.number} {a.name}</option>)}
              </select>
            </div>
            {form.category === "supplier" && (
              <>
                <div className="field">
                  <label className="label">{t("settings.vat_op_protocol")}</label>
                  <select className="select" value={form.protocol_117} disabled={ossLocked} onChange={(e) => setForm({ ...form, protocol_117: Number(e.target.value) })}>
                    <option value={0}>{t("common.no")}</option>
                    <option value={1}>{t("common.yes")}</option>
                  </select>
                </div>
                {form.protocol_117 === 1 && (
                  <>
                    <div className="field">
                      <label className="label">{t("settings.vat_op_protocol_kind")}</label>
                      <select className="select" value={form.protocol_kind} disabled={ossLocked} onChange={(e) => setForm({ ...form, protocol_kind: e.target.value, protocol_scope: e.target.value === "Услуга" ? form.protocol_scope : "Дневник покупки/продажби" })}>
                        <option value="">—</option>
                        {kinds.map((k) => <option key={k} value={k}>{k}</option>)}
                      </select>
                    </div>
                    <div className="field">
                      <label className="label">{t("settings.vat_op_protocol_scope")}</label>
                      <select className="select" value={form.protocol_scope} disabled={ossLocked || form.protocol_kind !== "Услуга"} onChange={(e) => setForm({ ...form, protocol_scope: e.target.value })}>
                        <option value="Дневник покупки/продажби">Дневник покупки/продажби</option>
                        <option value="Дневник продажби">Дневник продажби</option>
                      </select>
                    </div>
                  </>
                )}
              </>
            )}
            {form.extra_code === 33 && (
              <>
                <div className="field">
                  <label className="label">{t("invoices.oss_country")}</label>
                  <input className="input" value={form.oss_country} disabled={ossLocked} onChange={(e) => setForm({ ...form, oss_country: e.target.value.toUpperCase() })} />
                </div>
                <div className="field">
                  <label className="label">{t("oss.rate_kind")}</label>
                  <select className="select" value={form.oss_rate_kind} disabled={ossLocked} onChange={(e) => setForm({ ...form, oss_rate_kind: e.target.value })}>
                    <option value="standard">{t("oss.standard")}</option>
                    <option value="reduced">{t("oss.reduced")}</option>
                  </select>
                </div>
                <div className="field">
                  <label className="label">{t("oss.supply")}</label>
                  <select className="select" value={form.oss_supply_kind} disabled={ossLocked} onChange={(e) => setForm({ ...form, oss_supply_kind: e.target.value })}>
                    <option value="goods">{t("oss.goods")}</option>
                    <option value="services">{t("oss.services")}</option>
                  </select>
                </div>
              </>
            )}
          </div>
          <div style={{ display: "flex", gap: 8, marginTop: 12 }}>
            <button type="button" className="btn btn-primary" disabled={busy} onClick={save}>{t("common.save")}</button>
            <button type="button" className="btn" onClick={() => setForm(null)}>{t("common.cancel")}</button>
          </div>
        </div>
      )}
    </div>
  );
}