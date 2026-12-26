using System;

public class CPHInline
{
    // Указывать только имена аргументов, подтверждённые для установленной версии.
    private const string PaymentIdKey = "";
    private const string TestFlagKey = "";

    private string Presence(string key)
    {
        if (String.IsNullOrWhiteSpace(key))
            return "unmapped";

        object value;
        if (!args.TryGetValue(key, out value) || value == null ||
            (value is string && String.IsNullOrWhiteSpace((string)value)))
            return "missing";

        return "present";
    }

    public bool Execute()
    {
        CPH.WebsocketBroadcastJson(
            "{\"kind\":\"stream-effects.donations.v1\",\"provider\":\"DonationAlerts\"" +
            ",\"amount\":\"" + Presence("daAmount") + "\"" +
            ",\"currency\":\"" + Presence("daCurrency") + "\"" +
            ",\"payment_id\":\"" + Presence(PaymentIdKey) + "\"" +
            ",\"test_flag\":\"" + Presence(TestFlagKey) + "\"}");
        return true;
    }
}
