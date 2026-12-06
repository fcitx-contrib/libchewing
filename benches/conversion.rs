use chewing::conversion::ChewingEngine;
use chewing::conversion::Composition;
use chewing::conversion::ConversionEngine;
use chewing::conversion::ConvertCtx;
use chewing::conversion::Decoder;
use chewing::conversion::LatticeBuilder;
use chewing::conversion::RuleFilter;
use chewing::conversion::Symbol;
use chewing::dictionary::CompositeDict;
use chewing::dictionary::LookupStrategy;
use chewing::dictionary::StringTable;
use chewing::lm::LoadMode;
use chewing::lm::StaticDict;
use chewing::lm::StaticLm;
use chewing::user::UserDict;
use chewing::user::UserHistory;
use chewing::zhuyin::Syllable;
use criterion::BenchmarkId;
use criterion::Criterion;
use criterion::criterion_group;
use criterion::criterion_main;

fn convert_with_input(b: &mut criterion::Bencher<'_>, input: &&str) {
    let static_dict = StaticDict::open("build/static_data/static_dict.bin")
        .expect("Failed to open static_dict.bin");
    let dict = CompositeDict::new(static_dict, UserHistory::new(), UserDict::new());
    let engine = ChewingEngine {
        word_lattice_builder: LatticeBuilder {
            strategy: LookupStrategy::Standard,
        },
        decoder: Decoder {
            lm: StaticLm::open("build/static_data/static_lm.bin", LoadMode::Lazy)
                .expect("Failed to load static_lm.bin"),
            lambda: Decoder::LAMBDA,
        },
        rule_filter: RuleFilter::new(),
    };
    let mut st = StringTable::open("build/static_data/static_words.bin")
        .expect("Failed to load static_words.bin");

    let mut comp = Composition::new();
    for part in input.split_whitespace() {
        match part.parse::<Syllable>() {
            Ok(syl) => {
                comp.push(Symbol::Syllable(syl));
            }
            Err(_) => {
                let g = String::from(part);
                st.intern(&g);
                comp.push(Symbol::Grapheme(g));
            }
        }
    }

    let ctx = ConvertCtx {
        dict: &dict,
        string_table: &st,
    };
    b.iter(|| engine.convert(ctx, &comp))
}

fn criterion_benchmark(c: &mut Criterion) {
    let text100 = "ㄑㄧㄝ ㄏㄨㄢˋ ㄕㄨ ㄖㄨˋ ㄈㄚˇ ㄕˊ ㄗˋ ㄉㄨㄥˋ ㄙㄨㄥˋ ㄔㄨ ㄗㄨˇ ㄗˋ ㄑㄩ ㄉㄜ˙ ㄨㄣˊ ㄗˋ ， ㄌㄧˋ ㄖㄨˊ ㄉㄚˇ ㄗˋ ㄉㄠˋ ㄧ ㄅㄢˋ ㄢˋ C t r l + S h i f t ㄑㄧㄝ ㄏㄨㄢˋ ㄧㄥ ㄨㄣˊ ， ㄎㄜˇ ㄊㄨㄥˊ ㄕˊ ㄨㄢˊ ㄔㄥˊ 「 ㄙㄨㄥˋ ㄔㄨ ㄗㄨˇ ㄗˋ 」 ㄩˇ 「 ㄑㄧㄝ ㄏㄨㄢˋ ㄕㄨ ㄖㄨˋ ㄈㄚˇ 」 ㄌㄧㄤˇ ㄍㄜ˙ ㄉㄨㄥˋ ㄗㄨㄛˋ ， ㄨˊ ㄒㄩ ㄒㄧㄢ ㄢˋ E n t e r ㄗㄞˋ ㄑㄧㄝ ㄏㄨㄢˋ 。 ㄓㄜˋ ㄉㄨㄟˋ ㄒㄩ ㄎㄨㄞˋ ㄙㄨˋ ㄑㄧㄝ ㄏㄨㄢˋ ㄓㄨㄥ ㄧㄥ ㄨㄣˊ ㄉㄜ˙ ㄕˇ ㄩㄥˋ ㄓㄜˇ ㄌㄞˊ ㄕㄨㄛ ㄈㄟ ㄔㄤˊ ㄈㄤ ㄅㄧㄢˋ 。";
    let text250 = "ㄘㄨㄛˋ ㄨˋ ㄉㄜ˙ ㄒㄧㄡ ㄓㄥˋ ㄈㄤ ㄒㄧㄤˋ ： ㄗㄞˋ T S F A P I ㄓㄨㄥ ， ㄨㄟˋ ㄙㄨㄥˋ ㄔㄨ ㄉㄜ˙ ㄨㄣˊ ㄗˋ ㄔㄥ ㄨㄟˊ 「 ㄗㄨˇ ㄗˋ ㄑㄩ ( C o m p o s i t i o n ) 」 ， ㄎㄜˇ ㄕㄜˋ ㄉㄧㄥˋ 「 ㄗㄨˇ ㄗˋ ㄓㄨㄥ ㄓˇ ( O n C o m p o s i t i o n T e r m i n a t e d ) 」 ㄕˋ ㄐㄧㄢˋ ㄔㄨˇ ㄌㄧˇ ㄑㄧˋ 。 ㄍㄣ ㄐㄩˋ ㄨㄟˊ ㄖㄨㄢˇ ㄨㄣˊ ㄐㄧㄢˋ ， ㄘˇ ㄕˋ ㄐㄧㄢˋ ㄐㄧㄣˇ ㄗㄞˋ ㄗㄨˇ ㄗˋ ㄅㄟˋ 「 ㄑㄧㄤˊ ㄆㄛˋ ㄓㄨㄥ ㄓˇ 」 ㄕˊ ㄔㄨˋ ㄈㄚ ， ㄌㄧˋ ㄖㄨˊ ㄎㄞ ㄍㄨㄢ ㄏㄨㄛˋ ㄑㄧㄝ ㄏㄨㄢˋ ㄕㄨ ㄖㄨˋ ㄈㄚˇ 。 ㄨㄣˊ ㄐㄧㄢˋ ㄊㄧˊ ㄐㄧˊ 「 ㄕㄨ ㄖㄨˋ ㄈㄚˇ ㄎㄜˇ ㄐㄧㄝˋ ㄘˇ ㄐㄧ ㄏㄨㄟˋ ㄒㄧㄡ ㄍㄞˇ ㄗㄨˇ ㄗˋ 、 ㄏㄨㄢˊ ㄩㄢˊ ㄨㄣˊ ㄗˋ ㄏㄨㄛˋ ㄑㄧㄥ ㄔㄨˊ ㄗㄨˇ ㄗˋ 」 ， ㄖㄤˋ ㄨㄛˇ ㄨˋ ㄧˇ ㄨㄟˊ ㄅㄧˋ ㄒㄩ ㄗㄞˋ ㄘˇ ㄔㄨˇ ㄌㄧˇ ㄑㄧˋ ㄓㄨㄥ ㄑㄧㄤˊ ㄓˋ ㄙㄨㄥˋ ㄔㄨ ㄗㄨˇ ㄗˋ 。 ㄙㄨㄟ ㄖㄢˊ ㄒㄧㄡ ㄍㄞˇ ㄏㄡˋ ㄎㄢˋ ㄙˋ ㄧㄡˇ ㄒㄧㄠˋ ， ㄉㄢˋ ㄗㄞˋ ㄕˇ ㄩㄥˋ I m m 3 2 A P I ㄉㄜ˙ ㄖㄨㄢˇ ㄊㄧˇ ㄓㄨㄥ ㄖㄥˊ ㄨˊ ㄈㄚˇ ㄗˋ ㄉㄨㄥˋ ㄙㄨㄥˋ ㄔㄨ 。 ㄓㄜˋ ㄒㄧㄝ ㄖㄨㄢˇ ㄊㄧˇ ㄧ ㄌㄞˋ ㄒㄧˋ ㄊㄨㄥˇ ㄑㄧㄠˊ ㄐㄧㄝ ㄑㄧˋ ㄕˇ ㄩㄥˋ T S F ㄕㄨ ㄖㄨˋ ㄈㄚˇ ， ㄒㄧㄥˊ ㄨㄟˊ ㄩˇ ㄩㄢˊ ㄕㄥ T S F ㄧㄥˋ ㄩㄥˋ ㄅㄨˋ ㄊㄨㄥˊ ， ㄨㄛˇ ㄧ ㄉㄨˋ ㄖㄣˋ ㄨㄟˊ ㄓㄜˋ ㄕˋ ㄑㄧㄠˊ ㄐㄧㄝ ㄑㄧˋ ㄉㄜ˙ ㄒㄧㄢˋ ㄓˋ 。";
    let haha100 = "ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ ㄏㄚ";
    let test100 = "ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ ㄘㄜˋ";

    c.bench_with_input(
        BenchmarkId::new("conversion", "text100"),
        &text100,
        convert_with_input,
    );

    c.bench_with_input(
        BenchmarkId::new("conversion", "text250"),
        &text250,
        convert_with_input,
    );

    c.bench_with_input(
        BenchmarkId::new("conversion", "haha100"),
        &haha100,
        convert_with_input,
    );

    c.bench_with_input(
        BenchmarkId::new("conversion", "test100"),
        &test100,
        convert_with_input,
    );
}

criterion_group!(benches, criterion_benchmark);
criterion_main!(benches);
