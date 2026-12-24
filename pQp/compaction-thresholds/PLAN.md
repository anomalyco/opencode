# Plan: Modellabhängige Compaction-Schwellen

Stand 2026-12-24 · Umsetzungsvorlage und Abnahme (kurzgefasst, Details in `DEVELOPER.md` und `PAPER.md`)

## Ziel

Optionale, lokale Auslöseschwelle `E = min(B, T)` für automatische Compaction, konfigurierbar über Kontextklassen global sowie absolute Token-/Prozentwerte pro Provider und Modell. `B` bleibt die unveränderliche Overflow-Grenze.

## Reihenfolge

1. **Schema (`packages/schema`)**: `Threshold` + `compaction.thresholds`; `compactionThreshold` (`PositiveInt`) und `compactionThresholdPercent` (`Percent`) in `Provider.Settings`; beide in `Model.Settings` aufnehmen.
2. **Auflösung (`packages/core`)**: `DEFAULT_THRESHOLDS`, `triggerCeiling`, `thresholdTokens`, `shareTokens` in `session/compaction.ts`; Werte auf `model-resolver.ts:Resolved` tragen.
3. **Konfigurationsfluss**: `config/normalize.ts` dekodiert `thresholds` (ganzes Feld bei Fehler verwerfen); `config/plugin/observers.ts` reicht sie an den Compaction-Service weiter.
4. **Anschluss**: `due()` und Hintergrund-Vorbereitung auf `triggerCeiling` umstellen; `selectModel`-Budget bei `B` belassen.
5. **Doku**: `services/site/src/docs/content/compaction.mdx` ohne neue Überschriften ergänzen (17 Übersetzungen bleiben strukturgültig).
6. **Tests**: Akzeptanzmatrix `C01–C06`, Schema-Ablehnungsfälle, Normalisierung, bestehende Compaction-Suiten.

## Abnahmekriterien

- `E = min(B, T)` in beiden Pfaden; unbekanntes Fenster → `E = B`.
- Priorität: absoluter Wert > Modell-Prozent > Klasse > Buffer; Modell > Provider.
- Kleinste deckende Klasse gewinnt, Reihenfolge der Liste irrelevant; `thresholds: []` = altes Verhalten.
- Ungültige Werte scheitern sichtbar mit Feldpfad, keine teilweise Übernahme.
- Keine neuen Felder im Provider-Request (`nativeSettings`).
- Deterministisch: `bun run check` (35/35), Schema/Core-/Site-Checks, `check-translations.ts`, Site-Build.

## Provenienz

Ursprung: `pQp/OpenCode-Compaction-Plan.md` (intern), `pQp/OpenCode-Compaction-Ergebnis.md` (intern, inkl. Live-Nachweis), `c09a5f6726` + `bb6902238b` (Code auf Basis von `origin/dev` @ `32b6188ec4`), rebased auf `upstream/dev` @ `84968efb94` ohne Konflikte.
