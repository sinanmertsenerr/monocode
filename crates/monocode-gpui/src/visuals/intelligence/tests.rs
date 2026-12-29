use super::*;

fn offline(lines: &[&str]) -> Plan {
    let sentences: Vec<_> = lines.iter().map(|s| s.to_string()).collect();
    let plan = infer(&sentences, &AtomicBool::new(false)).unwrap();
    assert!(!plan.on_device);
    plan
}

#[test]
fn guards_preserve_unicode_boundaries_and_indices() {
    let run = |lines: &[String]| infer(lines, &AtomicBool::new(false));
    assert!(run(&[]).is_none());
    assert!(run(&["Bitti.".into(), "  ".into()]).is_none());
    assert!(run(&["A.\nB.".into()]).is_none());
    assert!(run(&["a\0b".into()]).is_none());
    assert!(run(&["ş".repeat(211)]).is_none());
    assert!(run(&vec!["Tamam.".into(); 17]).is_none());
    assert!(infer(&["Bitti.".into()], &AtomicBool::new(true)).is_none());
    assert_eq!(run(&["ş".repeat(210)]).unwrap().primary, 0);
    assert!(run(&vec!["Bitti.".into(); 16]).is_some());
}

#[test]
fn turkish_steps_keep_all_stages_in_original_order() {
    let plan = offline(&[
        "Geçiş üç aşamada biter.",
        "Önce ayarları dışarı aktar.",
        "Ardından yeni sürümü kur.",
        "Son olarak ayarları geri yükle.",
    ]);
    assert_eq!(plan.layout, Layout::Steps);
    assert_eq!(plan.related, [1, 2, 3]);
    assert_eq!(plan.primary, 1);
}

#[test]
fn distinguishes_options_from_steps_and_keeps_the_recommendation() {
    let plan = offline(&[
        "İlk seçenek yerel aramayı kullanır.",
        "İkinci seçenek uzak dizini tarar.",
        "Önerim yerel aramayı seçmen.",
    ]);
    assert_eq!(plan.layout, Layout::Options);
    assert_eq!(plan.related, [0, 1]);
    assert_eq!(plan.primary, 2);
    let plan = offline(&["Option A is faster.", "Option B uses less memory."]);
    assert_eq!(plan.layout, Layout::Options);
    assert_eq!(plan.related, [0, 1]);
}

#[test]
fn avoids_claiming_a_sequence_with_weak_or_conflicting_markers() {
    for lines in [
        &["İlk deneme başarısız.", "İkinci kez bağlantı kuruldu."][..],
        &["Son olarak çık.", "Önce kaydet."],
        &["Step 1: Open settings.", "Step 3: Confirm."],
        &["Option B is cheaper.", "Option A is faster."],
        &["1. Read logs.", "2. Tests failed."],
        &["The budget is unchanged.", "Birds fly south."],
    ] {
        let plan = offline(lines);
        assert_eq!(plan.layout, Layout::Summary);
    }
    let plan = offline(&["The budget is unchanged.", "Birds fly south."]);
    assert_eq!(plan.primary, 0);
    assert!(plan.related.is_empty());
}

#[test]
fn textrank_prefers_the_sentence_linking_two_topics() {
    let plan = offline(&[
        "Kıyıda rüzgâr esiyor.",
        "Bağlantı gecikmesi arttı.",
        "Bağlantı gecikmesi önbellek kapasitesini etkiliyor.",
        "Önbellek kapasitesi azaldı.",
    ]);
    assert_eq!(plan.layout, Layout::Summary);
    assert_eq!(plan.primary, 2);
    assert_eq!(plan.related, [1, 3]);
}

#[test]
fn summary_avoids_duplicates_and_includes_only_supporting_sentences() {
    let plan = offline(&[
        "The search index is available.",
        "The search index is available!",
        "The search index uses less memory.",
        "Rain is likely tomorrow.",
        "Result: The search index is available.",
    ]);
    assert_eq!(plan.primary, 4);
    assert_eq!(plan.related, [2]);
}

#[test]
fn a_labeled_caveat_is_not_lost_to_word_overlap() {
    let plan = offline(&[
        "Derleme dosyaları hazır.",
        "Sonuç: Uygulama açılıyor.",
        "Uyarı: Geri alma henüz sınanmadı.",
    ]);
    assert_eq!(plan.primary, 1);
    assert_eq!(plan.related, [2]);
}

#[test]
fn neither_invents_nor_truncates_a_long_sequence() {
    let lines = [
        "Step 1: Open settings.",
        "Step 2: Choose the account.",
        "Step 3: Change the address.",
        "Step 4: Confirm the address.",
        "Step 5: Sign out.",
    ];
    let plan = offline(&lines[..4]);
    assert_eq!(plan.layout, Layout::Steps);
    assert_eq!(plan.primary, 0);
    assert_eq!(plan.related, [0, 1, 2, 3]);
    let plan = offline(&lines);
    assert_eq!(plan.layout, Layout::Summary);
    assert_eq!(plan.primary, 0);
    assert!(plan.related.is_empty());
}

#[test]
fn accepts_only_valid_indices_and_layouts_from_the_native_boundary() {
    let cues = [Cue::Plain; 5];
    for raw in [
        [0, 0, 0, 0, 0, 0, 0],   // no generation
        [4, 0, 2, 0, 1, 0, 0],   // unknown layout
        [3, 5, 2, 0, 1, 0, 0],   // bad primary
        [1, 0, 1, 5, 0, 0, 0],   // bad related
        [1, 0, 1, 0, 0, 0, 0],   // summary repeats primary
        [1, 0, 4, 1, 2, 3, 4],   // too many extras
        [2, 0, 1, 2, 0, 0, 0],   // too few options
        [2, 0, 2, 2, 2, 0, 0],   // duplicate
        [3, 0, 2, 3, 1, 0, 0],   // reordered
        [3, 0, 255, 1, 2, 3, 4], // malformed length
        [3, 2, 2, 1, 2, 0, 0],   // step two as the opening instruction
    ] {
        assert!(model_plan(raw, &cues).is_none(), "{raw:?}");
    }
    let plan = model_plan([1, 4, 3, 0, 1, 3, 0], &cues).unwrap();
    assert_eq!(plan.layout, Layout::Summary);
    assert_eq!(plan.primary, 4);
    assert_eq!(plan.related, [0, 1, 3]);
    assert!(plan.on_device);
    let plan = model_plan([2, 1, 4, 0, 1, 2, 4], &cues).unwrap();
    assert_eq!(plan.layout, Layout::Options);
    assert_eq!(plan.related, [0, 1, 2, 4]);
    assert!(plan.on_device);
    let plan = model_plan([3, 0, 2, 1, 2, 0, 0], &cues).unwrap();
    assert_eq!(plan.layout, Layout::Steps);
    assert!(plan.on_device);
}

#[test]
fn a_model_cannot_relabel_or_skip_explicit_steps() {
    let cues = ["önce aç.", "sonra ayarla.", "son olarak kapat."].map(cue);
    assert!(model_plan([2, 0, 3, 0, 1, 2, 0], &cues).is_none());
    assert!(model_plan([3, 0, 2, 0, 2, 0, 0], &cues).is_none());
    assert!(model_plan([3, 0, 3, 0, 1, 2, 0], &cues).is_some());
}

#[test]
fn semantic_edges_connect_sentences_without_lexical_overlap() {
    let lines = [
        "the curtains are green.",
        "restart the machine.",
        "reboot your computer.",
        "power cycle a laptop.",
    ]
    .map(String::from);
    let mut edges = [[0.; LIMIT]; LIMIT];
    edges[1][0] = 0.28;
    edges[2][1] = 0.8;
    edges[3][2] = 0.7;
    let plan = rank::offline(&lines, &[Cue::Plain; 4], edges);
    assert_eq!(plan.primary, 2);
    assert_eq!(plan.related, [1, 3]);
    assert!(!plan.on_device);
}

#[test]
fn paired_alternatives_and_final_steps_include_the_last_sibling() {
    for lines in [
        [
            "Bir seçenek yerel depolamadır.",
            "Diğer seçenek bulut depolamadır.",
        ],
        [
            "One option is a local copy.",
            "Another option is an encrypted archive.",
        ],
    ] {
        let plan = offline(&lines);
        assert_eq!(plan.layout, Layout::Options);
        assert_eq!(plan.related, [0, 1]);
    }
    let plan = offline(&[
        "İlk olarak yedek al.",
        "Daha sonra dosyayı taşı.",
        "En son yedeği doğrula.",
    ]);
    assert_eq!(plan.related, [0, 1, 2]);
    let plan = offline(&[
        "First, copy the files.",
        "Next, update the app.",
        "Finally, restore the files.",
    ]);
    assert_eq!(plan.layout, Layout::Steps);
    assert_eq!(plan.related, [0, 1, 2]);
}

#[test]
fn does_not_treat_english_nouns_or_unsupported_lists_as_actions() {
    for lines in [
        &["First attempt failed.", "Next attempt succeeded."][..],
        &["Önce ayarları aç.", "Son olarak kapat.", "Sonra geri dön."],
        &["İlk seçenek hızlıdır.", "İkinci adım uzundur."],
    ] {
        assert_eq!(offline(lines).layout, Layout::Summary);
    }
}

#[test]
fn do_not_lose_a_negating_suffix_as_a_duplicate() {
    let plan = offline(&["Sonuç: İlk dosya yüklendi.", "İkinci dosya yüklenmedi."]);
    assert_eq!(plan.related, [1]);
    let plan = offline(&["Sonuç: Dosya yüklendi.", "Dosya yüklenmedi."]);
    assert_eq!(plan.related, [1]);
}

#[test]
fn a_summary_cannot_promote_a_later_stage_to_the_opening_instruction() {
    let cues = ["önce aç.", "sonra ayarla.", "son olarak kapat."].map(cue);
    assert!(model_plan([1, 2, 1, 0, 0, 0, 0], &cues).is_none());
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires a locally installed Turkish language model"]
fn native_bridge_returns_turkish_semantics_or_an_indexed_plan() {
    let lines = [
        "Aracı tekrar çalıştır.",
        "Otomobili yeniden başlat.",
        "Bugün hava çok soğuk.",
        "Derleme hatası düzeltildi.",
        "Koddaki sorun giderildi.",
        "Kahvaltıda yumurta yedim.",
    ]
    .map(str::to_owned);
    let mut native = Native::default();
    native.analyze(&lines, &AtomicBool::new(false));
    if native.selection[0] != 0 {
        let cues: Vec<_> = lines.iter().map(|line| cue(&line.to_lowercase())).collect();
        assert!(model_plan(native.selection, &cues).is_some());
        return;
    }
    if native.similarities.iter().flatten().all(|v| *v == 0.)
        && std::env::var_os("MONOCODE_REQUIRE_TURKISH_MODEL").is_none()
    {
        eprintln!("No local assets available for Turkish, ranking will use TextRank");
        return;
    }
    for i in [0, 3] {
        let near = native.similarities[i + 1][i];
        let unrelated = native.similarities[i + 2][i].max(native.similarities[i + 2][i + 1]);
        assert!(near > unrelated, "related={near}, unrelated={unrelated}");
    }
    assert!(
        native
            .similarities
            .iter()
            .flatten()
            .all(|v| (0.0..=1.0).contains(v))
    );
}
