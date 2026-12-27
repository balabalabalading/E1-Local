using System;
using System.Collections.Generic;
using System.Linq;
using System.Text.Json.Serialization;

namespace E1Local;

// Only the focused shortcut editor records a key. No global keyboard hook.
internal sealed record Chord(int Key, int[] Modifiers)
{
    private static int Group(int key) => key switch
    {
        160 or 161 => 1, 162 or 163 => 2, 164 or 165 => 4, _ => 0
    };
    public static bool Modifier(int key) => Group(key) != 0;
    internal int Mask => Modifiers.Aggregate(0, (mask,key) => mask | Group(key));
    internal bool Valid => Modifiers is { Length: <= 3 } && Modifiers.All(Modifier)
        && Modifiers.Select(Group).Distinct().Count() == Modifiers.Length
        && (Key is >= 112 and <= 123 || (Mask == 0 ? Key == 13 || Modifier(Key)
            : Key is 32 or >= 48 and <= 57 or >= 65 and <= 90));

    private static string Label(int key) => key switch
    {
        13 => "Enter", 32 => "空格", 160 => "左 Shift", 161 => "右 Shift",
        162 => "左 Ctrl", 163 => "右 Ctrl", 164 => "左 Alt", 165 => "右 Alt",
        >= 112 and <= 123 => $"F{key - 111}",
        _ => ((char)key).ToString()
    };
    public override string ToString() => string.Join(" + ", Modifiers.Append(Key).Select(Label));
}

internal sealed record Bindings
{
    // Windows starts with neutral function keys until the user configures
    // their application. The two volume keys have no default action.
    public Chord Toggle { get; init; } = new(120, []);
    public Chord Stop { get; init; } = new(13, []);
    public Chord Hold { get; init; } = new(121, []);
    public Chord? VolumeUp { get; init; }
    public Chord? VolumeDown { get; init; }

    [JsonIgnore]
    public bool IsDefault => Toggle is { Key:120, Modifiers.Length:0 }
        && Stop is { Key:13, Modifiers.Length:0 } && Hold is { Key:121, Modifiers.Length:0 }
        && VolumeUp == null && VolumeDown == null;

    public Chord? At(int code) => code switch
    {
        2 => Hold, 3 => Stop, 4 => Toggle, 5 => VolumeUp, 6 => VolumeDown,
        _ => throw new ArgumentOutOfRangeException(nameof(code))
    };

    [JsonIgnore]
    public bool Valid
    {
        get
        {
            var used = new HashSet<(int, int)>();
            for (int code = 2; code <= 6; ++code)
            {
                var chord = At(code);
                if (chord is null && code >= 5) continue;
                if (chord is not { Valid:true } || !used.Add((chord.Key, chord.Mask))) return false;
            }
            return true;
        }
    }

    public bool TryAssign(int code, Chord? chord, out Bindings result)
    {
        result = this;
        if (code is < 2 or > 6 || (code <= 4 && chord is null)) return false;
        var edit = code switch
        {
            2 => this with { Hold = chord! }, 3 => this with { Stop = chord! },
            4 => this with { Toggle = chord! }, 5 => this with { VolumeUp = chord },
            _ => this with { VolumeDown = chord }
        };
        if (!edit.Valid) return false;
        result = edit;
        return true;
    }
}
