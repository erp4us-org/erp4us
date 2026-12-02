const en = {
  details: 'Execution details',
  heading: 'Production execution',
  terms: 'Ship complete',
  termsHelp:
    'For ten Atlas modules, you can record ship-complete terms on this draft. Partial shipment is not permitted.',
  savedTerms: 'Shipment terms: ship complete',
  refresh: 'Refresh run evidence',
  busy: 'Checking owner records…',
  denied: 'The owner denied access in the current scope.',
  unavailable:
    'Owner evidence could not be verified. Refresh before continuing.',
  readinessMissing: 'No frozen make row was found for this assembly and line.',
  readinessIneligible:
    'This run is no longer eligible or Inventory cannot use its plan shape.',
  readinessReady: 'All direct inputs were held at the time of this check.',
  readinessBlocked: 'Production is blocked by missing held inputs.',
  observed: 'Observed (UTC)',
  frozenPlan: 'Frozen plan',
  output: 'Planned good output',
  input: 'Direct input',
  required: 'Required',
  held: 'Held for this run',
  missing: 'Missing',
  release: 'Release run',
  released: 'Run released',
  releaseMissing: 'No saved release was found.',
  completionMissing: 'No accepted actuals were found.',
  retry: 'Retry the same command',
  instructions: 'Released instructions',
  actualOutput: 'Measured good output (EA)',
  actualInput: 'Measured input (EA)',
  record: 'Record completion',
  recorded: 'Completion recorded',
  recordedHelp:
    'Manufacturing saved the actuals. This record does not confirm that Inventory posted stock.',
  actuals: 'Accepted actuals',
  invalid: 'Enter each measured whole-piece quantity explicitly.',
  variance:
    'Manufacturing rejected a difference from the released instructions. No completion was recorded by this request.',
  blocked:
    'Inventory no longer verifies all the inputs needed for release. Refresh the run evidence.',
  conflict:
    'The owner rejected the command because the evidence or saved record changed. Refresh before continuing.',
  uncertain:
    'The owner did not confirm the command outcome. Refresh the exact record or retry only the same command.',
  dispatch: 'Ship-complete dispatch',
  dispatchRefresh: 'Reopen dispatch',
  dispatchPieces: 'Dispatch quantity (EA)',
  dispatchSubmit: 'Request dispatch',
  dispatchInvalid: 'Enter a whole-piece quantity from 1 to 1000.',
  dispatchAbsent: 'No saved dispatch was found for this line.',
  dispatchHoldMissing:
    'Inventory has not confirmed the full hold for this line.',
  dispatchTermsMissing: 'This confirmed line has no ship-complete terms.',
  dispatchPending: 'Dispatch requested — stock posting pending',
  dispatchShipped: 'Dispatched — Inventory stock posted',
  dispatchFullRequired:
    'Sales rejected the quantity. Ship-complete terms require all remaining pieces together.',
  dispatchHelp:
    'Dispatch requests all outstanding pieces together. Inventory must still verify the hold and post stock.',
  dispatchPosting: 'Inventory posting',
};

export type ExecutionMessage = keyof typeof en;

const de: Record<ExecutionMessage, string> = {
  details: 'Ausführungsdetails',
  heading: 'Fertigungsausführung',
  terms: 'Nur vollständig liefern',
  termsHelp:
    'Für zehn Atlas-Module können Sie die vollständige Lieferung als Bedingung im Entwurf speichern. Teillieferungen sind nicht zulässig.',
  savedTerms: 'Lieferbedingung: nur vollständig liefern',
  refresh: 'Fertigungsnachweise aktualisieren',
  busy: 'Einträge der zuständigen Dienste werden geprüft…',
  denied:
    'Der zuständige Dienst hat den Zugriff im aktuellen Bereich verweigert.',
  unavailable:
    'Die Nachweise konnten nicht bestätigt werden. Aktualisieren Sie sie, bevor Sie fortfahren.',
  readinessMissing:
    'Für diese Baugruppe und Position wurde keine fixierte Fertigungsposition gefunden.',
  readinessIneligible:
    'Dieser Fertigungslauf ist nicht mehr zulässig oder die Planstruktur wird von der Bestandsverwaltung nicht unterstützt.',
  readinessReady:
    'Zum Prüfzeitpunkt waren alle direkten Einsatzteile reserviert.',
  readinessBlocked:
    'Die Fertigung ist durch fehlende reservierte Einsatzteile blockiert.',
  observed: 'Geprüft (UTC)',
  frozenPlan: 'Fixierter Plan',
  output: 'Geplante Gutmenge',
  input: 'Direktes Einsatzteil',
  required: 'Benötigt',
  held: 'Für diesen Lauf reserviert',
  missing: 'Fehlend',
  release: 'Fertigungslauf freigeben',
  released: 'Fertigungslauf freigegeben',
  releaseMissing: 'Keine gespeicherte Freigabe gefunden.',
  completionMissing: 'Keine akzeptierten Istmengen gefunden.',
  retry: 'Denselben Auftrag wiederholen',
  instructions: 'Freigegebene Anweisungen',
  actualOutput: 'Gemessene Gutmenge (EA)',
  actualInput: 'Gemessene Einsatzmenge (EA)',
  record: 'Fertigmeldung erfassen',
  recorded: 'Fertigmeldung erfasst',
  recordedHelp:
    'Die Fertigung hat die Istmengen gespeichert. Dieser Eintrag bestätigt keine Bestandsbuchung.',
  actuals: 'Akzeptierte Istmengen',
  invalid:
    'Geben Sie jede gemessene Stückzahl ausdrücklich als ganze Zahl ein.',
  variance:
    'Die Fertigung hat eine Abweichung von der Freigabe abgelehnt. Diese Anfrage hat keine Fertigmeldung erfasst.',
  blocked:
    'Die Bestandsverwaltung bestätigt nicht mehr alle nötigen Einsatzteile. Aktualisieren Sie die Nachweise.',
  conflict:
    'Der zuständige Dienst hat den Auftrag abgelehnt, weil sich der Nachweis oder der gespeicherte Eintrag geändert hat. Aktualisieren Sie den Stand.',
  uncertain:
    'Der zuständige Dienst hat das Ergebnis nicht bestätigt. Öffnen Sie den genauen Eintrag erneut oder wiederholen Sie ausschließlich denselben Auftrag.',
  dispatch: 'Versand als Komplettlieferung',
  dispatchRefresh: 'Versand erneut öffnen',
  dispatchPieces: 'Versandmenge (EA)',
  dispatchSubmit: 'Versand anfordern',
  dispatchInvalid: 'Geben Sie eine ganze Stückzahl von 1 bis 1000 ein.',
  dispatchAbsent:
    'Für diese Position wurde kein gespeicherter Versand gefunden.',
  dispatchHoldMissing:
    'Die Bestandsverwaltung hat die vollständige Reservierung für diese Position noch nicht bestätigt.',
  dispatchTermsMissing:
    'Für diese bestätigte Position wurde keine Komplettlieferung vereinbart.',
  dispatchPending: 'Versand angefordert — Bestandsbuchung ausstehend',
  dispatchShipped: 'Versandt — Bestand wurde gebucht',
  dispatchFullRequired:
    'Der Vertrieb hat die Menge abgelehnt. Bei einer Komplettlieferung müssen alle verbleibenden Stücke zusammen versandt werden.',
  dispatchHelp:
    'Der Versand umfasst alle ausstehenden Stücke. Die Bestandsverwaltung prüft noch die Reservierung und bucht den Bestand.',
  dispatchPosting: 'Bestandsbuchung',
};

export const executionMessages = { en, de };
