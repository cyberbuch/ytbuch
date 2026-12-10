"use client";

// Стъпките на месечното приключване: 3 амортизации, 4–5 бъдещи периоди,
// 6 месечно производство (вградено), 7 изписване на запаси, 8 приключване
// на разходи. Стъпка 6 се изпълнява тук или се маркира „без производство“.

import { useCallback, useEffect, useState } from "react";
import { api } from "../lib/api";
import { useI18n } from "./I18nProvider";
import { MfgMonthlyTab } from "./MfgMonthlyTab";

interface Step {
  no: number;
  key: string;
  status: string;
  ref_id: number;
  number: string;
  note: string;
}

function currentMonth(): string {
  const d = new Date();
  return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}`;
}

export function ClosingStepsPanel() {
  const { t } = useI18n();
  const [month, setMonth] = useState(currentMonth());
  const [steps, setSteps] = useState<Step[]>([]);
  const [unissued, setUnissued] = useState(0);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);

  const load = useCallback(async (m: string) => {
    if (!/^\d{4}-\d{2}$/.test(m)) return;
    setError("");
    try {
      const [y, mo] = m.split("-");
      const r = await api.get<{ steps: Step[]; unissued_117: number }>(`/v1/closing-steps?year=${y}&month=${Number(mo)}`);
      setSteps(r.steps);
      setUnissued(r.unissued_117 ?? 0);
    } catch (e) {
      setSteps([]);
      setUnissued(0);
      setError(e instanceof Error ? e.message : String(e));
    }
  }, []);

  useEffect(() => {
    void load(month);
  }, [month, load]);

  const skip = async () => {
    setBusy(true);
    setError("");
    try {
      await api.post("/v1/mfg-monthly/skip", { month });
      await load(month);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const step6 = steps.find((s) => s.key === "production");

  return (
    <div className="card content" style={{ marginTop: 18 }}>
      <h3 className="section-title">{t("closing.steps_title")}</h3>
      <div style={{ display: "flex", gap: 10, alignItems: "center", flexWrap: "wrap", marginBottom: 10 }}>
        <input className="input" type="month" style={{ maxWidth: 180 }} value={month} onChange={(e) => setMonth(e.target.value)} />
        <button className="btn" disabled={busy || !step6 || step6.ref_id > 0} onClick={() => void skip()}>
          {t("closing.skip")}
        </button>
      </div>
      {error && <div className="error-text">{error}</div>}
      <table className="table">
        <thead>
          <tr>
            <th>№</th>
            <th>{t("closing.step")}</th>
            <th>{t("mfg.status_col")}</th>
            <th>{t("mfg.number")}</th>
            <th className="num">{t("closing.unissued117")}</th>
          </tr>
        </thead>
        <tbody>
          {steps.map((s) => (
            <tr key={s.key}>
              <td>{s.no}</td>
              <td>{t(`closing.step.${s.key}`)}</td>
              <td>
                <span className={`badge ${s.status === "done" ? "badge-success" : "badge-danger"}`}>
                  {s.status === "done" ? t("closing.step_done") : t("closing.step_pending")}
                </span>
                {s.note ? ` · ${s.note === "skipped" ? t("closing.skip") : s.note}` : ""}
              </td>
              <td>{s.number}</td>
              <td className="num">{s.key === "protocols117" ? unissued : "—"}</td>
            </tr>
          ))}
        </tbody>
      </table>
      <div style={{ marginTop: 14 }}>
        <MfgMonthlyTab fixedMonth={month} />
      </div>
    </div>
  );
}