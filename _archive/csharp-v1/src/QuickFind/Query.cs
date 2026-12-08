using System.Text;
using System.Text.RegularExpressions;

namespace QuickFind;

internal enum KindFilter { Any, FilesOnly, FoldersOnly }

/// <summary>One word of a search. Matches the name, or the full path when it contains a backslash.</summary>
internal sealed record Term(string Text, bool Negate, bool PathMode, Regex? Pattern);

/// <summary>
/// A parsed search box. Words are ANDed. Supports:
///   "quoted phrase"   !word (exclude)   *.pdf / report?.txt (wildcards match the whole name)
///   folder\word (match the path)   ext:pdf;docx   file:   folder:   regex:^\d+\.png$
/// </summary>
internal sealed class Query
{
    public List<Term> Terms { get; } = new();
    public HashSet<string>? Extensions { get; private set; }
    public HashSet<string>? ExcludedExtensions { get; private set; }
    public KindFilter Kind { get; private set; }
    /// <summary>The first plain word, used to put exact and starts-with name matches first.</summary>
    public string? RankText { get; private set; }
    public string? Error { get; private set; }

    public bool IsEmpty => Terms.Count == 0 && Extensions is null && ExcludedExtensions is null && Kind == KindFilter.Any;

    public static Query Parse(string text)
    {
        var q = new Query();
        foreach (var raw in Tokenize(text))
        {
            var token = raw;
            bool negate = false;
            if (token.Length > 1 && token[0] == '!') { negate = true; token = token[1..]; }

            if (StartsWith(token, "ext:"))
            {
                HashSet<string> set;
                if (negate) set = q.ExcludedExtensions ??= new HashSet<string>(StringComparer.OrdinalIgnoreCase);
                else set = q.Extensions ??= new HashSet<string>(StringComparer.OrdinalIgnoreCase);
                foreach (var e in token[4..].Split([';', ',', '|'], StringSplitOptions.RemoveEmptyEntries))
                    set.Add(e.TrimStart('.', '*'));
                continue;
            }
            // !file: means folders only, and !folder: means files only.
            if (token.Equals("file:", StringComparison.OrdinalIgnoreCase) || token.Equals("files:", StringComparison.OrdinalIgnoreCase))
            { q.Kind = negate ? KindFilter.FoldersOnly : KindFilter.FilesOnly; continue; }
            if (token.Equals("folder:", StringComparison.OrdinalIgnoreCase) || token.Equals("folders:", StringComparison.OrdinalIgnoreCase))
            { q.Kind = negate ? KindFilter.FilesOnly : KindFilter.FoldersOnly; continue; }
            if (StartsWith(token, "regex:"))
            {
                var pattern = token[6..];
                if (pattern.Length == 0) continue;
                try
                {
                    var rx = new Regex(pattern, RegexOptions.IgnoreCase | RegexOptions.CultureInvariant | RegexOptions.Compiled,
                        TimeSpan.FromMilliseconds(50));
                    q.Terms.Add(new Term(pattern, negate, pattern.Contains(@"\\"), rx));
                }
                catch (ArgumentException e) { q.Error = "Bad regex: " + e.Message; }
                continue;
            }

            var word = token.Replace('/', '\\');
            if (word.Length == 0) continue;
            bool pathMode = word.Contains('\\');
            Regex? wildcard = null;
            if (word.IndexOfAny(['*', '?']) >= 0)
            {
                if (word.All(c => c == '*')) continue; // "*" alone matches everything
                wildcard = new Regex(WildcardToRegex(word),
                    RegexOptions.IgnoreCase | RegexOptions.CultureInvariant | RegexOptions.Compiled);
            }
            q.Terms.Add(new Term(word, negate, pathMode, wildcard));
            if (!negate && !pathMode && wildcard is null && q.RankText is null) q.RankText = word;
        }
        return q;
    }

    static bool StartsWith(string s, string prefix) => s.StartsWith(prefix, StringComparison.OrdinalIgnoreCase);

    internal static string WildcardToRegex(string pattern)
    {
        var sb = new StringBuilder("^");
        foreach (var c in pattern)
            sb.Append(c switch { '*' => ".*", '?' => ".", _ => Regex.Escape(c.ToString()) });
        return sb.Append('$').ToString();
    }

    internal static IEnumerable<string> Tokenize(string text)
    {
        var sb = new StringBuilder();
        bool quoted = false;
        foreach (var c in text)
        {
            if (c == '"') { quoted = !quoted; continue; }
            if (char.IsWhiteSpace(c) && !quoted)
            {
                if (sb.Length > 0) { yield return sb.ToString(); sb.Clear(); }
                continue;
            }
            sb.Append(c);
        }
        if (sb.Length > 0) yield return sb.ToString();
    }
}
