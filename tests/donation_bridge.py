"""Автономная проверка действия Streamer.bot: Python 3 и Mono."""

import json
from pathlib import Path
import subprocess
import tempfile


stub = r"""
public partial class CPHInline
{
    System.Collections.Generic.Dictionary<string, object> args =
        new System.Collections.Generic.Dictionary<string, object>();

    static class CPH
    {
        public static void WebsocketBroadcastJson(string data) { Console.WriteLine(data); }
    }

    static int Main()
    {
        var action = new CPHInline();
        if (!action.Execute()) return 1;
        var fields = action.args;
        fields["daAmount"] = " \t";
        fields["daCurrency"] = null;
        fields["daAmountMain"] = 1;
        fields["name"] = fields["text"] = "private-marker";
        if (!action.Execute()) return 1;
        fields["daAmount"] = 0;
        fields["idKey"] = "id-marker";
        if (!action.Execute()) return 1;
        fields["daCurrency"] = "currency-marker";
        fields["testKey"] = false;
        return action.Execute() ? 0 : 1;
    }
}
"""

source = Path("integrations/streamerbot/DonationAlertsProbe.cs").read_text(encoding="utf-8")
source = source.replace("public class CPHInline", "public partial class CPHInline")
with tempfile.TemporaryDirectory() as work:
    for mapped in (False, True):
        if mapped:
            source = source.replace('PaymentIdKey = ""', 'PaymentIdKey = "idKey"')
            source = source.replace('TestFlagKey = ""', 'TestFlagKey = "testKey"')
        Path(work, "test.cs").write_text(source + "\n" + stub, encoding="utf-8")
        subprocess.run(["mcs", "test.cs"], cwd=work, check=True)
        lines = subprocess.check_output(["mono", "test.exe"], cwd=work).splitlines()
        expected = []
        for amount, currency in [("missing", "missing")] * 2 + [("present", "missing"), ("present", "present")]:
            report = {
                "kind": "stream-effects.donations.v1", "provider": "DonationAlerts",
                "amount": amount, "currency": currency,
                "payment_id": amount if mapped else "unmapped",
                "test_flag": currency if mapped else "unmapped",
            }
            expected.append(json.dumps(report, separators=(",", ":")).encode())
        if lines != expected:
            raise SystemExit("Нарушен контракт отчёта DonationAlerts")
print("DonationAlertsProbe: OK")
