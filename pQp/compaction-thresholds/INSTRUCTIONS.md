# Instructions für den Agenten: Compaction-Schwellen einstellen

Diese Datei beschreibt **nur das Funktions- und Bedienwissen** für einen OpenCode-Agenten, der die Modellabhängigen Compaction-Schwellen korrekt konfiguriert. Kein Design, kein Veröffentlichungskontext.

## Grundregel

Der Agent schreibt die Einstellung in `opencode.json` (bzw. in die vom User genutzte Config-Datei), niemals in den Provider-Request. Alle drei Felder sind **lokale Policy** und werden vor dem Senden an das Modell entfernt.

Zusammenhang: `E = min(B, T)`.

- `B` = bestehende Buffer-Grenze, unverändert.
- `T` = aufgelöste Schwelle, nie größer als `B`. Eine Schwelle kann Compaction also nur **früher** auslösen.

## Priorität (höchste zuerst)

| Priorität | Wo | Feld | Typ |
|---|---|---|---|
| 1 | `provider.<id>.models.<model>.settings` (ersetzt Provider-Ebene) | `compactionThreshold` | positive Ganzzahl (Input-Tokens) |
| 2 | `provider.<id>.models.<model>.settings` (ersetzt Provider-Ebene) | `compactionThresholdPercent` | `"1%"` bis `"99%"` |
| 3 | global `compaction.thresholds` | `[{ "context", "percent" }]` | `context` positive Ganzzahl, `percent` `"1%"` bis `"99%"` |
| 4 | nur `compaction.buffer` | – | bestehendes Verhalten |

Defaults ohne Konfiguration: `<=300000 → "80%"`, `<=600000 → "50%"`, `<=1300000 → "30%"`, `<=5000000 → "12%"`, darüber `"12%"`.

## Wie der User es sagen kann → was der Agent tut

| User-Äußerung (sinngemäß) | Aktion des Agenten |
|---|---|
| „Kompaktiere bei 250k Tokens" | `settings.compactionThreshold: 250000` auf dem genannten Modell/Provider setzen; ohne Modellbezug Provider-Ebene. |
| „Kompaktiere bei 50 % vom Fenster" | `settings.compactionThresholdPercent: "50%"` setzen. |
| „Kleine Fenster bei 80 %, große bei 12 %" | `compaction.thresholds` mit den passenden `context`-Grenzen global setzen. |
| „Wie vorher / ohne Klassen" | `compaction.thresholds: []` setzen (ersetzt die Defaults vollständig). |
| „Mehr Reserve / später kompaktieren" | `compaction.buffer` erhöhen oder die Schwelle anheben (nie über `B` hinaus wirksam). |
| „Dieses Modell soll anders als die anderen" | Feld auf Modellebene setzen; Modellwert ersetzt Providerwert. |

## Sauberes Pattern (einzuhaltende Reihenfolge)

1. **Scope klären:** Global (alle Modelle), Provider, oder ein konkretes Modell? Kein Feld raten.
2. **Eine Quelle pro Zweck:** Absolute Tokens *oder* Prozent *oder* Klassen – nicht drei widersprüchliche Werte für denselben Zweck. Falls mehrere gesetzt sind, vorher die Prioritätstabelle prüfen und ggf. aufräumen.
3. **Klassen ordnen:** Die Liste wird vor der Auswahl intern sortiert; Schreibreihenfolge ist egal. Die **kleinste** Klasse mit `context >= Fenster` gewinnt, oberhalb der letzten gilt die letzte.
4. **Schwelle über `keep` halten:** Liegt `T` unter Systemprompt + `compaction.keep`, entsteht nach jeder Compaction sofort die nächste. Für `keep: 15000` also deutlich über ~20k wählen; für Tests mit 64k-Fenster und 15k `keep` lag 60 % (38,4k) im grünen Bereich, 25,6k in einer Schleife.
5. **Validieren:** `bun run check` bzw. die Config-Normalisierung laufen lassen. Ungültige Werte werden mit Feldpfad gemeldet (`invalid [compaction, thresholds]`), nicht teilweise übernommen.
6. **Nicht verwechseln:** `compactionThreshold` ist die *Auslöseschwelle*, nicht `limit.input` (technisches Request-Limit) und nicht `compaction.buffer` (Reserve). `context-usage` zeigt weiterhin `B`.

## Beispiel: vollständige, gültige Config

```json
{
  "compaction": {
    "keep": { "tokens": 4000 },
    "thresholds": [
      { "context": 300000, "percent": "80%" },
      { "context": 600000, "percent": "50%" },
      { "context": 1300000, "percent": "30%" },
      { "context": 5000000, "percent": "12%" }
    ]
  },
  "provider": {
    "ollama": {
      "models": {
        "ibm/granite4.1:3b": {
          "compactionThresholdPercent": "60%",
          "limit": { "context": 64000, "output": 4000 }
        }
      }
    }
  }
}
```

## Ungültige Werte (nie vorschlagen)

- `compactionThreshold`: `0`, negativ, Bruch, Zahlenstring, `"80%"`, `true`, `null`.
- `compactionThresholdPercent` / `percent`: `"0%"`, `"100%"`, nackte Zahl.
- `context`: `0`, negativ, fehlend; ein einziger fehlerhafter Eintrag verwirft die gesamte `thresholds`-Liste.

## Wenn der User nur „stell das optimal ein" sagt

Keine Zahl erfinden: die vier Default-Klassen sind bereits aktiv und decken die üblichen Fenstercluster ab. Erst nach konkreter Angabe von Fenster, Modell oder Zielwert eine explizite Einstellung schreiben.
