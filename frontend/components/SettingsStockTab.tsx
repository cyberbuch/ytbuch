"use client";

import { FormEvent, useCallback, useEffect, useState } from "react";
import { useI18n } from "./I18nProvider";
import { ACTIVE_COMPANY_EVENT, api, fetchAll, getActiveCompany, ListResponse } from "../lib/api";
import { fetchCompanyLocations, CompanyLocation } from "../lib/locations";

interface Account {
  id: number;
  number: string;
  name: string;
}

interface Rule {
  id: number;
  kind: string;
  inventory_account_id: number;
  offset_account_id: number;
  clearing_account_id: number;
}

const KINDS = ["goods", "production", "material"] as const;

function label(accounts: Account[], id: number): string {
  const a = accounts.find((x) => x.id === id);
  return a ? `${a.number} ${a.name}` : "";
}

export function SettingsStockTab() {
  const { t } = useI18n();
  const [accounts, setAccounts] = useState<Account[]>([]);
  const [rules, setRules] = useState<Rule[]>([]);
  const [kind, setKind] = useState<(typeof KINDS)[number]>("goods");
  const [inventory, setInventory] = useState(0);
  const [offset, setOffset] = useState(0);
  const [clearing, setClearing] = useState(0);
  const [error, setError] = useState("");
  const [saving, setSaving] = useState(false);
  const [locations, setLocations] = useState<CompanyLocation[]>([]);
  const [priority, setPriority] = useState<number[]>([]);
  const [companyId, setCompanyId] = useState(0);
  const [settingsRaw, setSettingsRaw] = useState<Record<string, unknown>>({});

  const load = useCallback(async () => {
    setError("");
    try {
      const [acc, pack, locs, comp] = await Promise.all([
        fetchAll<Account>("/v1/accounts"),
        api.get<ListResponse<Rule>>("/v1/stock/rules"),
        fetchCompanyLocations(),
        getActiveCompany(),
      ]);
      setAccounts(acc);
      setRules(pack.items ?? []);
      setLocations(locs);
      const cid = (comp as { id?: number }).id ?? 0;
      setCompanyId(cid);
      const raw = (comp as { settings?: string }).settings ?? "";
      let parsed: Record<string, unknown> = {};
      try {
        parsed = raw ? JSON.parse(raw) : {};
      } catch {
        parsed = {};
      }
      setSettingsRaw(parsed);
      const pr = Array.isArray(parsed.location_priority) ? (parsed.location_priority as number[]) : [];
      setPriority(pr.filter((x) => locs.some((l) => l.id === x)));
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }, []);

  useEffect(() => {
    load();
    const onChange = () => load();
    window.addEventListener(ACTIVE_COMPANY_EVENT, onChange);
    return () => window.removeEventListener(ACTIVE_COMPANY_EVENT, onChange);
  }, [load]);

  async function add(e: FormEvent) {
    e.preventDefault();
    setSaving(true);
    setError("");
    try {
      await api.post("/v1/stock/rules", {
        kind,
        inventory_account_id: inventory,
        offset_account_id: offset,
        clearing_account_id: kind === "production" ? clearing : 0,
      });
      setInventory(0);
      setOffset(0);
      setClearing(0);
      await load();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setSaving(false);
    }
  }

  async function remove(id: number) {
    setError("");
    try {
      await api.del(`/v1/stock/rules/${id}`);
      await load();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  }

  return (
    <div className="card card-pad" style={{ maxWidth: 880 }}>
      <h2 style={{ marginTop: 0 }}>{t("stock.rules.title")}</h2>
      <p className="muted">{t("stock.rules.hint")}</p>
      {error && <div className="error-text">{error}</div>}
      <form onSubmit={add}>
        <div className="form-grid">
          <div className="field">
            <label className="label">{t("stock.rules.kind")}</label>
            <select className="select" value={kind} onChange={(e) => setKind(e.target.value as (typeof KINDS)[number])}>
              {KINDS.map((k) => (
                <option key={k} value={k}>
                  {t(`stock.rules.kind.${k}`)}
                </option>
              ))}
            </select>
          </div>
          <AccountField label={t("stock.rules.inventory")} accounts={accounts} value={inventory} onChange={setInventory} pick={t("stock.rules.pick")} />
          <AccountField label={t("stock.rules.offset")} accounts={accounts} value={offset} onChange={setOffset} pick={t("stock.rules.pick")} />
          {kind === "production" && (
            <AccountField label={t("stock.rules.clearing")} accounts={accounts} value={clearing} onChange={setClearing} pick={t("stock.rules.pick")} />
          )}
        </div>
        <div className="form-actions">
          <button className="btn btn-primary" disabled={saving || inventory <= 0 || offset <= 0 || (kind === "production" && clearing <= 0)}>
            {t("stock.rules.add")}
          </button>
        </div>
      </form>
      {rules.length === 0 ? (
        <div className="muted">{t("stock.rules.empty")}</div>
      ) : (
        <table className="table">
          <thead>
            <tr>
              <th>{t("stock.rules.kind")}</th>
              <th>{t("stock.rules.inventory")}</th>
              <th>{t("stock.rules.offset")}</th>
              <th>{t("stock.rules.clearing")}</th>
              <th />
            </tr>
          </thead>
          <tbody>
            {rules.map((r) => (
              <tr key={r.id}>
                <td>{t(`stock.rules.kind.${r.kind}`)}</td>
                <td>{label(accounts, r.inventory_account_id)}</td>
                <td>{label(accounts, r.offset_account_id)}</td>
                <td>{r.clearing_account_id > 0 ? label(accounts, r.clearing_account_id) : ""}</td>
                <td>
                  <button type="button" className="btn" onClick={() => remove(r.id)}>
                    {t("common.delete")}
                  </button>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
      <div className="card content" style={{ marginTop: 18 }}>
        <h3 className="section-title">{t("stock.priority_title")}</h3>
        <p className="muted">{t("stock.priority_hint")}</p>
        <table className="table">
          <tbody>
            {[...priority, ...locations.filter((l) => !priority.includes(l.id)).map((l) => l.id)].map((id, i, arr) => {
              const loc = locations.find((l) => l.id === id);
              if (!loc) return null;
              return (
                <tr key={id}>
                  <td>{i + 1}. {loc.name}</td>
                  <td>
                    <div className="icon-actions">
                      <button type="button" className="btn btn-sm" disabled={i === 0} onClick={() => {
                        const next = arr.slice();
                        [next[i - 1], next[i]] = [next[i], next[i - 1]];
                        setPriority(next);
                      }}>{t("stock.up")}</button>
                      <button type="button" className="btn btn-sm" disabled={i === arr.length - 1} onClick={() => {
                        const next = arr.slice();
                        [next[i + 1], next[i]] = [next[i], next[i + 1]];
                        setPriority(next);
                      }}>{t("stock.down")}</button>
                    </div>
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
        <button
          type="button"
          className="btn btn-primary"
          disabled={saving || !companyId}
          onClick={async () => {
            setSaving(true);
            setError("");
            try {
              await api.patch(`/v1/companies/${companyId}`, { settings: JSON.stringify({ ...settingsRaw, location_priority: priority }) });
            } catch (e) {
              setError(e instanceof Error ? e.message : String(e));
            } finally {
              setSaving(false);
            }
          }}
        >
          {t("stock.priority_save")}
        </button>
      </div>
    </div>
  );
}

function AccountField({
  label: text,
  accounts,
  value,
  onChange,
  pick,
}: {
  label: string;
  accounts: Account[];
  value: number;
  onChange: (id: number) => void;
  pick: string;
}) {
  return (
    <div className="field">
      <label className="label">{text}</label>
      <select className="select" value={String(value)} onChange={(e) => onChange(Number(e.target.value) || 0)}>
        <option value="0">{pick}</option>
        {accounts.map((a) => (
          <option key={a.id} value={a.id}>
            {a.number} {a.name}
          </option>
        ))}
      </select>
    </div>
  );
}
