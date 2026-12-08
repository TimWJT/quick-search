using QuickFind;
using Xunit;

public class FileIndexTests
{
    // C:\Users\Tim\Docs\notes.md, notes-old.txt, report.pdf, my notes\ (folder), C:\Windows\notes.exe
    static (FileIndex index, int vol) Build()
    {
        var index = new FileIndex();
        int vol = index.AddVolume("C:");
        index.LoadVolume(vol, new List<RawEntry>
        {
            new(10, 5, "Users", true),
            new(11, 10, "Tim", true),
            new(12, 11, "Docs", true),
            new(13, 12, "notes.md", false),
            new(14, 12, "notes-old.txt", false),
            new(15, 12, "report.pdf", false),
            new(16, 11, "my notes", true),
            new(20, 5, "Windows", true),
            new(21, 20, "notes.exe", false),
            new(22, 20, "Notes", false),
        });
        return (index, vol);
    }

    static List<string> Find(FileIndex index, string text) =>
        index.Search(Query.Parse(text)).Select(index.FullPath).ToList();

    [Fact]
    public void Builds_full_paths()
    {
        var (index, _) = Build();
        Assert.Contains(@"C:\Users\Tim\Docs\notes.md", Find(index, "notes.md"));
    }

    [Fact]
    public void Exact_names_come_first_then_starts_with_then_contains()
    {
        var (index, _) = Build();
        var hits = Find(index, "notes");
        // Exact ("Notes", and "notes.md"/"notes.exe" count as exact), then "notes-old.txt", then "my notes".
        Assert.Equal(5, hits.Count);
        Assert.Equal(@"C:\Users\Tim\my notes", hits[^1]);
        Assert.Equal(@"C:\Users\Tim\Docs\notes-old.txt", hits[^2]);
        Assert.Equal(@"C:\Windows\Notes", hits[0]);
    }

    [Fact]
    public void Words_are_anded_and_bang_excludes()
    {
        var (index, _) = Build();
        Assert.Equal([@"C:\Users\Tim\Docs\notes-old.txt"], Find(index, "notes old"));
        Assert.DoesNotContain(@"C:\Users\Tim\Docs\notes-old.txt", Find(index, "notes !old"));
    }

    [Fact]
    public void Ext_and_negated_ext()
    {
        var (index, _) = Build();
        Assert.Equal([@"C:\Users\Tim\Docs\report.pdf"], Find(index, "ext:pdf"));
        var notPdf = Find(index, "!ext:pdf");
        Assert.DoesNotContain(@"C:\Users\Tim\Docs\report.pdf", notPdf);
        Assert.Contains(@"C:\Users\Tim\Docs\notes.md", notPdf);
        Assert.Contains(@"C:\Users", notPdf);   // folders have no extension, so they stay
    }

    [Fact]
    public void File_and_folder_filters_and_their_negations()
    {
        var (index, _) = Build();
        Assert.Equal([@"C:\Users\Tim\my notes"], Find(index, "notes folder:"));
        Assert.DoesNotContain(@"C:\Users\Tim\my notes", Find(index, "notes file:"));
        Assert.Equal([@"C:\Users\Tim\my notes"], Find(index, "notes !file:"));
    }

    [Fact]
    public void Path_terms_match_across_the_folder_and_name()
    {
        var (index, _) = Build();
        Assert.Equal([@"C:\Users\Tim\Docs\notes.md"], Find(index, @"docs\notes.m"));
        Assert.Equal(3, Find(index, @"tim\docs\").Count);
        Assert.Equal([@"C:\Windows\notes.exe"], Find(index, "windows/notes.e"));
        Assert.Empty(Find(index, @"docs\windows"));
    }

    [Fact]
    public void Wildcards_match_the_whole_name()
    {
        var (index, _) = Build();
        Assert.Equal([@"C:\Users\Tim\Docs\notes.md"], Find(index, "*.md"));
        Assert.Equal([@"C:\Users\Tim\Docs\report.pdf"], Find(index, "rep?rt.*"));
        Assert.Empty(Find(index, "port"[..2] + "*.zip"));
    }

    [Fact]
    public void Live_changes_show_up_in_sorted_order()
    {
        var (index, vol) = Build();
        index.Apply(vol, [new Change(false, 30, 12, "aaa notes.txt", false)]);   // created
        index.Apply(vol, [new Change(false, 15, 11, "zz notes report.pdf", false)]);  // renamed + moved
        index.Apply(vol, [new Change(true, 14, 0, "", false)]);                   // deleted

        var hits = Find(index, "notes");
        Assert.DoesNotContain(@"C:\Users\Tim\Docs\notes-old.txt", hits);
        Assert.Contains(@"C:\Users\Tim\zz notes report.pdf", hits);
        int a = hits.IndexOf(@"C:\Users\Tim\Docs\aaa notes.txt");
        int m = hits.IndexOf(@"C:\Users\Tim\my notes");
        int z = hits.IndexOf(@"C:\Users\Tim\zz notes report.pdf");
        Assert.True(a >= 0 && a < m && m < z, string.Join(" | ", hits));
        Assert.Empty(Find(index, "report.pdf ext:md"));
    }

    [Fact]
    public void Moving_a_folder_updates_the_paths_inside_it()
    {
        var (index, vol) = Build();
        Assert.Contains(@"C:\Users\Tim\Docs\notes.md", Find(index, "notes.md"));
        index.Apply(vol, [new Change(false, 12, 20, "Docs", true)]);   // move Docs under Windows
        Assert.Equal([@"C:\Windows\Docs\notes.md"], Find(index, "notes.md"));
    }

    [Fact]
    public void Rebuilding_the_order_keeps_results_the_same()
    {
        var (index, vol) = Build();
        index.Apply(vol, [new Change(false, 30, 12, "b notes.txt", false)]);
        var before = Find(index, "notes");
        index.RebuildOrder();
        Assert.Equal(0, index.PendingCount);
        Assert.Equal(before, Find(index, "notes"));
    }

    [Fact]
    public void Empty_query_lists_everything_but_the_drive_root()
    {
        var (index, _) = Build();
        Assert.Equal(10, Find(index, "").Count);
        Assert.Equal(10, index.Count);
    }
}

public class QueryTests
{
    [Fact]
    public void Quotes_keep_spaces()
    {
        var q = Query.Parse("\"my notes\" ext:md;txt");
        Assert.Single(q.Terms);
        Assert.Equal("my notes", q.Terms[0].Text);
        Assert.Equal(2, q.Extensions!.Count);
    }

    [Fact]
    public void Bad_regex_reports_an_error()
    {
        Assert.NotNull(Query.Parse("regex:([").Error);
    }

    [Fact]
    public void Star_alone_matches_everything()
    {
        Assert.True(Query.Parse("*").IsEmpty);
    }

    [Theory]
    [InlineData(500, "500 B")]
    [InlineData(2048, "2 KB")]
    [InlineData(5 * 1024 * 1024, "5 MB")]
    public void Sizes_read_nicely(long bytes, string text) => Assert.Equal(text, ResultRow.FormatSize(bytes));
}
