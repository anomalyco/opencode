---
name: compaction-threshold-setup
description: Use when a user wants to understand, configure, tune, activate, or roll back automatic context-size compaction thresholds.
---

# Compaction-Schwellen gemeinsam einrichten

Lies `pQp/compaction-thresholds/INSTRUCTIONS.md` auf diesem Branch und folge der Anleitung vollständig. Erkläre zuerst alle Optionen und Grenzen, frage nach Zielen, Modellen, Fenstern und wirksamer Konfiguration. Begründe den effektiven Auslöser anhand `E = min(B, T)`; prüfe Vorrang und die Untergrenze aus Systemprompt und `keep`.

Zeige vor jeder Dateiänderung den konkret gewählten Zielzustand, den Rückbau und das optionale Git- oder Backup-Angebot. Warte danach auf ein ausdrückliches Go. Bei fehlenden Angaben oder Änderungen am Vorschlag erneut besprechen und spiegeln. Nutze aktuelle Branch-Quellen; behaupte keine Skill-Wiederherstellung aus dem anderen PR-Branch.
