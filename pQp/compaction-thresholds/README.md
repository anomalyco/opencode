# Package: Modellabhängige Compaction-Schwellen

Stand 2026-12-24 · Publish-Branch `publish/compaction-thresholds` · Basis `upstream/dev` @ `84968efb94`

## Das Problem

OpenCode kompaktiert automatisch am gepufferten Prompt-Deckel: Kontextfenster minus `buffer` (Standard 15 %, mindestens 16k Reserve). Diese eine Regel gilt für alle Modelle, obwohl sich die Fenster um mehr als eine Größenordnung unterscheiden. Ein Modell mit 4 Mio. Token wird bei derselben relativen Auslastung kompaktiert wie eines mit 250k – viel zu früh für die Kosten, während ein kleines Fenster bei derselben Prozentzahl zu spät drankommt. `buffer` ist die einzige Prozentsteuerung, verschiebt aber zugleich die Request-Grenze. Eine feste Tokenzahl pro Modell müsste für jedes Modell einzeln gepflegt werden und kann nicht „80 % bei kleinen, 12 % bei großen Fenstern" ausdrücken.

## Was wir uns dabei gedacht haben

Technisches Eingabelimit, Qualitätsgrenze und Kostenbudget sind drei verschiedene Größen. Statt die bestehende Schutzgrenze zu ersetzen, bekommt sie eine **zusätzliche, niedrigere Auslöseschwelle**: `E = min(B, T)`.

- `B` bleibt die bewährte Overflow-Grenze aus `calculateCeiling` und darf **niemals** nach oben verschoben werden.
- `T` kommt aus genau einer Quelle mit fester Priorität: absolute Token-Schwelle pro Modell → Prozent-Schwelle pro Modell → Kontextklasse aus `compaction.thresholds`.
- Kontextklassen gruppieren Modelle nach Fenstergröße statt nach Namen: neue Modelle sind sofort sinnvoll abgedeckt, ohne eine Regel pro Modell.
- Alles ist lokale Steuerung: die Felder werden vor dem Provider-Request entfernt und nie an die Inferenz-API gesendet.

## Was du als User bekommst

1. **Sofort bessere Defaults, ohne Konfiguration:** Vier Kontextklassen (≤300k → 80 %, ≤600k → 50 %, ≤1,3M → 30 %, ≤5M → 12 %) decken die realen Modell-Cluster ab.
2. **Eigene Klassen global:** `compaction.thresholds` ersetzt die Defaults vollständig; `thresholds: []` stellt das alte Verhalten wieder her.
3. **Feinsteuerung pro Provider und Modell:** `compactionThreshold` (absolute Input-Tokens) oder `compactionThresholdPercent` (`"1%"` bis `"99%"`):
   - Modellwert ersetzt den Providerwert,
   - absoluter Wert gewinnt über Prozent,
   - Modell-Prozent gewinnt über Kontextklassen.
4. **Fail-loud:** `0`, negative Zahlen, `"0%"`, `"100%"`, fehlende Felder oder ungültige Klassen erzeugen eine sichtbare Diagnose mit Feldpfad statt still ignoriert zu werden.
5. **Kein Risiko für den Request:** Die Schwelle kann Compaction nur **früher**, nie später auslösen; ein unbekanntes Fenster bleibt Overflow-only (Auslösung erst bei Provider-Ablehnung).

### Schnellbeispiel

```json
{
  "compaction": {
    "thresholds": [
      { "context": 300000, "percent": "80%" },
      { "context": 600000, "percent": "50%" },
      { "context": 1300000, "percent": "30%" },
      { "context": 5000000, "percent": "12%" }
    ]
  },
  "provider": {
    "example": {
      "models": {
        "small": { "settings": { "compactionThresholdPercent": "50%" } },
        "large": { "settings": { "compactionThreshold": 250000 } }
      }
    }
  }
}
```

## Wichtige Hinweise

- **Schwelle nicht zu niedrig setzen:** Liegt `T` unter Systemprompt + `compaction.keep`, liegt der Kontext direkt nach jeder Compaction wieder darüber und es folgt eine Compaction-Schleife. Deshalb deutlich über `keep` bleiben.
- **Nativer Modus und `keep` bleiben unberührt:** Die Schwelle entscheidet nur, *wann*, nicht *was* zusammengefasst wird.
- **`context-usage`-Anzeige** nutzt weiterhin `B`, nicht `E`.
- **Wie stelle ich das ein?** Sag deinem Agenten einfach, was du willst („kompaktiere bei 250k", „50 % für dieses Modell", „kleine Fenster bei 80 %, große bei 12 %"). Die exakte Config-Steuerung steht in `INSTRUCTIONS.md`.

## Verwandte Dokumente

- `INSTRUCTIONS.md` – wie der Agent die Einstellung korrekt setzt
- `DEVELOPER.md` – Architektur, Dateien, Tests, PR-Review
- `PAPER.md` – Gedanken, Entscheidungen, warum die Umsetzung so gebaut ist
- `PLAN.md` – Umsetzungsreihenfolge und Abnahme
