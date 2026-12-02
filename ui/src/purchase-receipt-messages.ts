const en = {
  receiptCheckIntent: 'Check current receipt intent',
  receiptIntentAbsent:
    'No current intent was found at the time of this check. A write may still be in flight. If recovering an earlier action, check again rather than entering the lot again.',
  receiptIntentUnavailable:
    'The current receipt intent could not be verified. Check again before continuing.',
  receiptIntentMismatch:
    'Inventory did not verify the same receipt intent. Do not enter another lot; check the current intent again.',
  receiptFirstHelp:
    'Prepare a first lot only if you have verified that it is physically present and has not already been entered.',
  receiptNextHelp:
    'Prepare a next lot only for a distinct physical delivery. This acknowledges the exact confirmed receipt above, not an unresolved delivery.',
  receiptPrepareFirst: 'Prepare first lot',
  receiptPrepareNext: 'Prepare a distinct next lot',
  receiptPrepared: 'Prepared physical lot',
  receiptPreparedHelp:
    'Preparing this lot did not move stock. Confirm only if this is the physical lot you received and intend to post.',
  receiptConfirmUnknown:
    'Inventory has not confirmed the outcome of this lot. Check the current intent or retry only the same receipt.',
  receiptPrepareUnknown:
    'Inventory has not confirmed preparation of this lot. Check the current intent or retry only the same preparation.',
  receiptRetryPrepare: 'Retry the same preparation',
  receiptRecoveryHelp:
    'An absent or older snapshot does not rule out a write in flight. Do not enter the lot again or infer its outcome from current allocation.',
};

export type ReceiptMessage = keyof typeof en;

const de: Record<ReceiptMessage, string> = {
  receiptCheckIntent: 'Aktuellen Empfangsvorgang prüfen',
  receiptIntentAbsent:
    'Zum Prüfzeitpunkt wurde kein aktueller Empfangsvorgang gefunden. Ein Schreibvorgang kann noch laufen. Prüfen Sie einen früheren Vorgang erneut, statt die Lieferung nochmals einzugeben.',
  receiptIntentUnavailable:
    'Der aktuelle Empfangsvorgang konnte nicht bestätigt werden. Prüfen Sie ihn vor dem Fortfahren erneut.',
  receiptIntentMismatch:
    'Inventory konnte denselben Empfangsvorgang nicht bestätigen. Geben Sie keine weitere Lieferung ein, sondern prüfen Sie den aktuellen Vorgang erneut.',
  receiptFirstHelp:
    'Bereiten Sie eine erste Lieferung nur vor, wenn sie tatsächlich eingegangen ist und noch nicht erfasst wurde.',
  receiptNextHelp:
    'Bereiten Sie eine weitere Lieferung nur für tatsächlich getrennt eingegangene Ware vor. Dabei bestätigen Sie den oben gezeigten Beleg, nicht eine ungeklärte Lieferung.',
  receiptPrepareFirst: 'Erste Lieferung vorbereiten',
  receiptPrepareNext: 'Weitere getrennte Lieferung vorbereiten',
  receiptPrepared: 'Vorbereitete Lieferung',
  receiptPreparedHelp:
    'Durch die Vorbereitung wurde kein Bestand bewegt. Bestätigen Sie nur die tatsächlich eingegangene Lieferung, die Sie buchen möchten.',
  receiptConfirmUnknown:
    'Inventory hat das Ergebnis für diese Lieferung nicht bestätigt. Prüfen Sie den aktuellen Empfangsvorgang oder wiederholen Sie nur dieselbe Buchung.',
  receiptPrepareUnknown:
    'Inventory hat die Vorbereitung für diese Lieferung nicht bestätigt. Prüfen Sie den aktuellen Empfangsvorgang oder wiederholen Sie nur dieselbe Vorbereitung.',
  receiptRetryPrepare: 'Dieselbe Vorbereitung wiederholen',
  receiptRecoveryHelp:
    'Ein fehlender oder älterer Stand schließt einen laufenden Schreibvorgang nicht aus. Erfassen Sie die Lieferung nicht erneut und leiten Sie ihr Ergebnis nicht aus der aktuellen Zuteilung ab.',
};

export const receiptMessages = { en, de };
