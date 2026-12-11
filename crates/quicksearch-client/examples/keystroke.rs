//! Times what one keystroke in the window costs against the running service: the search
//! (500 rows, like the window's first page) plus the type filter counts, with Tim's default
//! hide clause. `cargo run --release -p quicksearch-client --example keystroke [word]`

use std::time::Instant;

use quicksearch_client::{Conn, Frecency, frecency, pin};
use quicksearch_proto::{Fields, QueryOptions, QueryRequest};

const HIDE: &str = r#"!hidden: !"\node_modules\" !"\.git\" !"\AppData\Local\Temp\" !"\AppData\Roaming\Microsoft\Windows\Recent\" !"\__pycache__\" !"\.venv\" !"\$Recycle.Bin\" !"\Windows\WinSxS\" !"\INetCache\""#;
const TYPES: [&str; 7] = [
    "",
    "ext:png;jpg;jpeg;gif;webp;bmp;ico;svg;heic;tif;tiff;avif",
    "file:",
    "folder:",
    "ext:pdf;doc;docx;xls;xlsx;ppt;pptx;odt;ods;odp;rtf;txt;md;csv;epub",
    "ext:rs;ts;tsx;js;jsx;py;c;cpp;h;hpp;cs;go;java;json;toml;yaml;yml;md;html;css;ps1;sh;iss",
    "ext:mp4;mkv;mov;avi;webm;wmv;m4v;flv",
];

fn join(parts: &[&str]) -> String {
    parts.iter().filter(|p| !p.is_empty()).copied().collect::<Vec<_>>().join(" ")
}

fn main() {
    let word = std::env::args().nth(1).unwrap_or_else(|| "notepad".into());
    let hide = std::env::var("NOHIDE").map(|_| String::new()).unwrap_or_else(|_| HIDE.into());
    let mut c = Conn::open().expect("service running");
    let table = frecency::default_path().as_deref().map(Frecency::load).unwrap_or_default();
    eprintln!("frecency entries: {}", table.entries.len());
    let opts = QueryOptions { fuzzy: true, ..Default::default() };
    println!("{:<10} {:>9} {:>9} {:>9} {:>9} {:>9}", "typed", "rows ms", "svc ms", "counts ms", "total ms", "hits");
    let (mut sr, mut sc) = (0.0, 0.0);
    for round in 0..3 {
        for n in 1..=word.len() {
            let typed = &word[..n];
            let t = Instant::now();
            let req = QueryRequest {
                text: join(&[typed, &hide]),
                offset: 0,
                max: 500,
                sort: Default::default(),
                options: opts,
                fields: Fields(Fields::SIZE.0 | Fields::MODIFIED.0 | Fields::ATTRIBUTES.0),
            };
            let mut rows = 0;
            let mut got = Vec::new();
            let h = c
                .query(&req, |r| {
                    rows += 1;
                    got.push(r.clone());
                    Ok(())
                })
                .unwrap();
            let rows_ms = t.elapsed().as_secs_f64() * 1e3;
            let tp = Instant::now();
            let pins = pin::pinned(&mut c, &table, &req, &got).unwrap().len();
            let pin_ms = tp.elapsed().as_secs_f64() * 1e3;
            let rows_ms = rows_ms + pin_ms;
            let t2 = Instant::now();
            // The one-request counts (new services), else one search per type like before.
            let creq = quicksearch_proto::CountsRequest {
                base: join(&[typed, &hide]),
                options: QueryOptions { count_only: true, fuzzy: true, ..Default::default() },
                types: TYPES.iter().map(|t| t.to_string()).collect(),
            };
            if std::env::var_os("EACH").is_some() || c.counts(&creq).is_err() {
                for ty in TYPES {
                    let req = QueryRequest {
                        text: join(&[typed, ty, &hide]),
                        max: 0,
                        options: QueryOptions { count_only: true, fuzzy: true, ..Default::default() },
                        ..Default::default()
                    };
                    c.query(&req, |_| Ok(())).unwrap();
                }
            }
            let counts_ms = t2.elapsed().as_secs_f64() * 1e3;
            if round == 2 {
                sr += rows_ms;
                sc += counts_ms;
                println!(
                    "{typed:<10} {rows_ms:>9.2} {:>9.2} {counts_ms:>9.2} {:>9.2} {:>9} pins {pins} in {pin_ms:.2} ms",
                    h.elapsed_us as f64 / 1e3,
                    rows_ms + counts_ms,
                    h.total
                );
            }
        }
    }
    println!("sum: rows {sr:.1} ms, counts {sc:.1} ms, total {:.1} ms", sr + sc);
}
