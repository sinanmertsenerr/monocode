use super::summary;
use monocode_core::visual::{Node, ShowcaseItem, TextSize, ThemeColor};

fn text(value: &str) -> Node {
    Node::Text {
        text: value.into(),
        size: TextSize::Body,
        color: ThemeColor::Ink,
    }
}

#[test]
fn turkish_anchor_and_one_warning_beat_incidental_details() {
    let answer =
        "> **[Aktarım / Sonuç]:** **İçe aktarma** %23,5 hızlandı. Ölçüm üç kez tekrarlandı.

- Tasarım da değişti.
- **Uyarı:** Eski yedekleri silme.
- Risk: Büyük dosyalar yavaş açılabilir.";
    assert_eq!(
        summary(answer, &text("Başka içerik")),
        "İçe aktarma %23,5 hızlandı. Uyarı: Eski yedekleri silme."
    );
}

#[test]
fn explicit_takeaway_and_warning_heading_win_in_english() {
    let answer = "Here are my notes.

**Summary:** The [cache](https://host.invalid/private) is ready. It took 4.5 seconds.

### Warning
Back up your data first.

More details here.";
    assert_eq!(
        summary(answer, &text("Fallback")),
        "The cache is ready. Back up your data first."
    );
}

#[test]
fn ignores_visual_markers_markdown_noise_and_non_prose() {
    let answer = r#"# Rapor
![İç görsel](visual:id)

~~~sh
echo "UYARI: gizli"
~~~

| Durum | Sonuç |
|---|---|
| risk | özel |

~~Eski sonuç.~~ [Ölçüm](https://internal.invalid) tamamlandı `make all`.

https://internal.invalid/?q=private

**DİKKAT:** Henüz canlıda denenmedi."#;
    assert_eq!(
        summary(answer, &text("Başka içerik")),
        "Ölçüm tamamlandı. DİKKAT: Henüz canlıda denenmedi."
    );
}

#[test]
fn credentials_and_local_references_never_become_the_takeaway() {
    for unsafe_text in [
        "token=alpha123",
        "Authorization: Bearer alpha123",
        "API anahtarı: çok gizli değer",
        "ŞİFRE: örnek",
        "Şifrem: renkli balık",
        "OTP: 123456",
        "Doğrulama kodu: 123456",
        "api_key: örnek değer",
        "sk-proj-short",
        "xoxp-short",
        "aA0123456789AbCdEfGhijk",
        "# Parola\nkirmiziAyri",
        "Parola:\n\nkirmiziAyri",
        "> **[Şifre]:** kirmiziAyri",
        "sk-abcdefghijabcdefghij",
        "-----BEGIN PRIVATE KEY-----\nprivate words\n-----END PRIVATE KEY-----",
        "/Users/ada/private.txt",
        "/Users/ada/My Local Folder/notes.txt",
        r"C:\Users\Ada\private.txt",
        "src/config.rs:31",
        "https://host.invalid/reset?key=123",
        "me@example.org",
        "www.example.org",
        "[[slnc 5000]]",
    ] {
        assert_eq!(
            summary(unsafe_text, &text("Rapor hazır.")),
            "Rapor hazır.",
            "{unsafe_text}"
        );
    }
}

#[test]
fn sensitive_inline_labels_never_leave_the_value_as_prose() {
    for label in [
        "`Password`",
        "**`ŞİFRE`**",
        "`API_KEY`",
        "`API` key",
        "API `key`",
        "Pass`word`",
        "Pass<code>word</code>",
        "<code>Pass<b>word</b></code>",
        "`Şifreler`",
        "<code>Parola</code>",
        "<kbd>OTP</kbd>",
        "~~Password~~",
    ] {
        let answer = format!("{label}: deneme123.");
        assert_eq!(summary(&answer, &text("")), "", "{label}");
        assert_eq!(summary("", &text(&answer)), "", "{label}");
    }
    let answer = "### `Password`\n\ndeneme123\n\n### Sonuç\nYedek hazır.";
    assert_eq!(summary(answer, &text("")), "Yedek hazır.");
}

#[test]
fn a_separate_private_value_does_not_hide_later_public_paragraphs() {
    for label in ["Parola:", "`Password:`", "`Şifre`:", "<code>PIN:</code>"] {
        let answer = format!("{label}\n\nkırmızı balık.");
        assert_eq!(summary(&answer, &text("")), "", "{label}");
        let answer = format!("{answer}\n\nSonuç: Testler geçti. Uyarı: Yayınlama.");
        assert_eq!(
            summary(&answer, &text("")),
            "Testler geçti. Uyarı: Yayınlama.",
            "{label}"
        );
    }
}

#[test]
fn hidden_blocks_cannot_end_a_private_section_or_consume_its_value() {
    for content in [
        "Parola:\n\n![Kart](visual:card)\n\nkırmızı balık.",
        "# Parola\n\n<details>\n\n## İç başlık\n\n</details>\n\nkırmızı balık.",
    ] {
        let answer = format!("{content}\n\n## Sonuç\nİşlem tamamlandı.");
        assert_eq!(summary(&answer, &text("")), "İşlem tamamlandı.");
        assert_eq!(summary(content, &text("")), "");
    }
}

#[test]
fn skips_only_the_sensitive_sentence_and_preserves_the_result_and_warning() {
    for private in [
        "Password: deneme123.",
        "`Password`: deneme123.",
        "`Şifre`: kırmızı balık.",
        "<code>Parola</code>: kırmızı balık.",
    ] {
        let answer =
            format!("İlk not. {private} **Sonuç:** Şifreleme etkin. **Uyarı:** Yedeği silme.");
        assert_eq!(
            summary(&answer, &text("")),
            "Şifreleme etkin. Uyarı: Yedeği silme.",
            "{private}"
        );
    }
}

#[test]
fn hidden_html_and_nested_code_cannot_supply_the_result_or_warning() {
    for hidden in [
        "<span hidden>Sonuç: Yanlış.</span>",
        "<span aria-hidden=\"true\">Uyarı: Yanlış.</span>",
        "<span style=\"display: none\">Sonuç: Yanlış.</span>",
        "<think>Uyarı: Yanlış.</think>",
        "<PRIVATE>Sonuç: Yanlış.</PRIVATE>",
        "<analysis>Sonuç: Yanlış.</analysis>",
        "<span hidden><span>Başlık</span> Uyarı: Yanlış.</span>",
        "<code><kbd>F1</kbd> Uyarı: Yanlış.</code>",
        "<details>\n<summary>Ek</summary>\n\nUyarı: Yanlış.\n\n</details>",
        "<script>\nSonuç: Yanlış.\n</script>",
        "```sh\nSonuç: Yanlış.\nUyarı: Yanlış.\n```",
    ] {
        let answer = format!("{hidden}\n\n**Sonuç:** Testler geçti. **Dikkat:** Henüz yayınlama.");
        assert_eq!(
            summary(&answer, &text("")),
            "Testler geçti. Dikkat: Henüz yayınlama.",
            "{hidden}"
        );
    }
}

#[test]
fn an_omitted_inline_statement_does_not_swallow_a_visible_warning() {
    for hidden in [
        "<code>Do not run.</code>",
        "<span hidden>Parola: örnek</span>",
    ] {
        let answer = format!("**Sonuç:** Yedek hazır. {hidden} **Dikkat:** Aslını silme.");
        assert_eq!(
            summary(&answer, &text("")),
            "Yedek hazır. Dikkat: Aslını silme."
        );
    }
}

#[test]
fn skips_private_sections_but_keeps_public_findings_and_safety_instructions() {
    let answer = "# Parola\ngeçici değer\n\n## Sonuç\nŞifreleme etkin.\n\nDikkat: Yedekleri sakla.";
    assert_eq!(
        summary(answer, &text("")),
        "Şifreleme etkin. Dikkat: Yedekleri sakla."
    );
    for warning in [
        "Do not deploy yet.",
        "The change cannot be reverted.",
        "Windows’ta denemedim.",
    ] {
        let answer = format!("Tests passed. {warning}");
        assert_eq!(summary(&answer, &text("")), answer);
    }
}

#[test]
fn never_turn_an_inline_negation_into_permission() {
    for line in [
        "Do `not` deploy.",
        "Do `not.` deploy.",
        "Do <code>not</code> deploy.",
        "Güncelleme başarılı `değil`.",
        "Bu işlem güvenli `değildir`.",
        "Bu işlem güvenli `degil`.",
        "İşlem güvenli `değilse` başlat.",
        "Güncelleme başarılı <kbd>değil</kbd>.",
    ] {
        assert_eq!(summary(line, &text("")), "");
    }
}

#[test]
fn ignores_inline_html_code_and_keeps_a_standalone_negative_finding() {
    let answer = "<code>npm install. Warning: shell output.</code>\n\nRisk yok.";
    assert_eq!(summary(answer, &text("Başka içerik.")), "Risk yok.");
}

#[test]
fn skips_filler_numeric_followups_and_uses_the_warned_action() {
    let answer = "Tabii. Güncelleme hazır. 5 test geçti. ⚠️ Yedekleri sakla.";
    assert_eq!(
        summary(answer, &text("")),
        "Güncelleme hazır. Yedekleri sakla."
    );
    let answer = "Rapor hazır. Dikkat! Dosyayı silme.";
    assert_eq!(summary(answer, &text("")), "Rapor hazır. Dosyayı silme.");
    let answer = "İki seçenek\n\n- **Kısa kasa** — Geçide sığar.\n- Yüksek kasa";
    assert_eq!(summary(answer, &text("")), "Kısa kasa — Geçide sığar.");
}

#[test]
fn preserves_a_negative_result_when_an_explicit_warning_follows() {
    let answer = "İki test başarısız. Logları kontrol ettim. Uyarı: Yayınlama.";
    assert_eq!(
        summary(answer, &text("")),
        "İki test başarısız. Uyarı: Yayınlama."
    );
    let answer = "Rapor hazır. Risk yok. Uyarı: Kapatma.";
    assert_eq!(summary(answer, &text("")), "Rapor hazır. Uyarı: Kapatma.");
    let answer = "Rapor hazır. Kısıt: Windows’ta denemedim.";
    assert_eq!(summary(answer, &text("")), answer);
}

#[test]
fn preserves_decimals_ordinals_and_a_soft_wrapped_condition() {
    let answer = "2. adımda ancak izin verirsen\nveriler 3.14 saniyede taşınır. Diğer bilgiler.";
    assert_eq!(
        summary(answer, &text("")),
        "2. adımda ancak izin verirsen veriler 3.14 saniyede taşınır."
    );
}

#[test]
fn rejects_sensitive_data_supplied_directly_to_the_voice_control() {
    for line in [
        "[[slnc 5000]]",
        "Parolam: örnek",
        "token=abc",
        "https://example.org",
        "/Users/a/file",
        "Bir\niki",
    ] {
        assert!(!super::prose::readable(line), "{line}");
    }
    assert!(super::prose::readable(
        "İşlem tamamlandı. Dikkat: Veriyi sakla."
    ));
}

#[test]
fn byte_limit_cannot_turn_a_clipped_turkish_negation_into_a_result() {
    for (claim, tail) in [
        ("Sonuç: Yayın güvenli", " değil."),
        ("Sonuç: Yayın güvenli\n", "değil."),
        ("Sonuç: Yayın güvenli de", "ğil."),
    ] {
        let prefix = "Testler tamamlandı. Uyarı: Önce yedek al. ";
        let room = 6144 - prefix.len() - claim.len() - usize::from(tail.starts_with('ğ'));
        let answer = format!("{prefix}{}{claim}{tail}", " ".repeat(room));
        assert_eq!(
            summary(&answer, &text("")),
            "Testler tamamlandı. Uyarı: Önce yedek al.",
            "{claim}"
        );
    }
}

#[test]
fn exactly_full_complete_answer_keeps_the_final_result() {
    let result = "Sonuç: Tüm testler geçti";
    let answer = format!(
        "İlk not.{}{result}",
        " ".repeat(6144 - "İlk not.".len() - result.len())
    );
    assert_eq!(summary(&answer, &text("")), "Tüm testler geçti.");
}

#[test]
fn a_late_cut_preserves_a_complete_markdown_takeaway_and_warning() {
    let head = "> **[Sonuç]:** Testler geçti. **Uyarı:** Yayınlama. ";
    let answer = format!("{head}{}", "Daha fazla ayrıntı ".repeat(400));
    assert_eq!(
        summary(&answer, &text("")),
        "Testler geçti. Uyarı: Yayınlama."
    );
}

#[test]
fn no_unfinished_claims_or_lost_negation_when_time_is_short() {
    let long = format!("Bu değişiklik {} güvenli değil.", "çok ".repeat(44));
    assert_eq!(
        summary(&long, &text("Değişiklik bekliyor.")),
        "Değişiklik bekliyor."
    );
    let answer = format!("{long} Uyarı: İşlemi onaylama.");
    assert_eq!(summary(&answer, &text("")), "Uyarı: İşlemi onaylama.");
    let answer = format!(
        "{} işe yarar. Uyarı: Önce kayıtları yedekle.",
        "Bu yöntem ".repeat(15)
    );
    let output = summary(&answer, &text(""));
    assert!(output.ends_with("Uyarı: Önce kayıtları yedekle."));
    assert!(output.split_whitespace().count() <= 32);
    assert!(output.chars().count() <= 210);
}

#[test]
fn selected_showcase_summary_beats_hidden_details_and_other_options() {
    let option = |summary: &str| ShowcaseItem {
        title: "Seçenek".into(),
        summary: summary.into(),
        view: text("Önizleme"),
        details: Some(text("Risk: gizli ayrıntı")),
    };
    let node = Node::Showcase {
        items: vec![
            option("Diğer seçenek."),
            option("**Kısa kasa** geçide sığar."),
        ],
        selected: 1,
        compare: true,
    };
    assert_eq!(
        summary("![Görsel](visual:demo)", &node),
        "Kısa kasa geçide sığar."
    );
}

#[test]
fn fallback_walks_layout_and_uses_visible_warning_without_narrating_controls() {
    let mut tree = Node::Card {
        children: vec![
            Node::Input {
                label: "Hesap".into(),
                value: "Kişisel bilgi".into(),
                placeholder: None,
                handler: "change".into(),
            },
            Node::Code {
                source: "gizli kod".into(),
                language: "js".into(),
                start_line: 1,
            },
            Node::File {
                path: "private.txt".into(),
                poster: None,
                line: 1,
            },
        ],
        gap: 4.,
    };
    assert_eq!(summary("", &tree), "");
    if let Node::Card { children, .. } = &mut tree {
        children.push(text("Tüm testler geçti."));
        children.push(Node::Text {
            text: "Yayını başlatmadan önce yedek al.".into(),
            size: TextSize::Small,
            color: ThemeColor::Warning,
        });
    }
    assert_eq!(
        summary("", &tree),
        "Tüm testler geçti. Yayını başlatmadan önce yedek al."
    );
}

#[test]
fn fallback_never_infers_a_status_from_a_metric() {
    let node = Node::Stat {
        label: "Gecikme".into(),
        value: "38 ms".into(),
        detail: None,
        color: ThemeColor::Negative,
        delta: Some("+5%".into()),
        trend: vec![],
        lower_is_better: true,
    };
    assert_eq!(summary("", &node), "Gecikme: 38 ms.");
    assert_eq!(
        summary("Sonuç henüz doğrulanmadı.", &node),
        "Sonuç henüz doğrulanmadı."
    );
}

#[test]
fn metric_fallback_uses_actual_units_and_does_not_compute_a_percentage() {
    let gauge = Node::Gauge {
        label: "Mesafe".into(),
        value: 2.5,
        min: 0.,
        max: 5.,
        unit: Some("km".into()),
        color: ThemeColor::Positive,
    };
    assert_eq!(summary("", &gauge), "Mesafe: 2.5 km.");
    let progress = Node::Progress {
        label: "Testler".into(),
        value: 7.,
        max: 12.,
        detail: None,
        color: ThemeColor::Ink,
    };
    assert_eq!(summary("", &progress), "Testler: 7/12.");
}

#[cfg(not(target_os = "macos"))]
#[gpui::test]
fn unsupported_platform_keeps_the_summary_and_never_starts_audio(cx: &mut gpui::TestAppContext) {
    use gpui::AppContext;
    let view = cx.new(super::VisualView::empty);
    view.update(cx, |view, cx| {
        let text = summary("İşlem bitti.", &text(""));
        assert_eq!(text, "İşlem bitti.");
        assert!(!super::Speech::available());
        view.speech.toggle(&text, cx);
        assert!(!view.speech.playing());
        assert!(view.speech.error().is_some());
        view.speech.stop();
        assert!(view.speech.error().is_none());
    });
}

#[test]
fn only_the_original_outcome_and_warning_survive_a_wrong_model_choice() {
    use crate::visuals::intelligence::{Layout, Plan};
    let input = super::prose::Picks::for_ranking(
        "Giriş eski görünüyordu. **Sonuç:** Mesajlar artık çevrimdışı açılıyor. Uyarı: Kayıtlar henüz eşitlenmedi."
    ).unwrap();
    let plan = Plan {
        primary: 0,
        related: vec![1, 2],
        layout: Layout::Summary,
        on_device: true,
    };
    let digest = super::semantic::digest(&input, &plan).unwrap();
    assert_eq!(
        digest.summary,
        "Mesajlar artık çevrimdışı açılıyor. Uyarı: Kayıtlar henüz eşitlenmedi."
    );
    assert!(digest.tree.validate().is_ok());
    assert!(super::semantic::digest(&input, &Plan { primary: 5, ..plan }).is_none());
}

#[test]
fn narrative_ranking_excludes_hidden_sensitive_and_incomplete_sentences() {
    let text = "İlk cümle tamamlandı.\n\n`Password`: deneme123\n\n<details>Özel değer.</details>\n\nBu kodu `run` dene.\n\nSırada rapor var.\n\n";
    let extended = format!("{text}{} artık sorun yaratmaz.", "uzun ".repeat(1800));
    let input = super::prose::Picks::for_ranking(&extended).unwrap();
    assert_eq!(input.lines, ["İlk cümle tamamlandı.", "Sırada rapor var."]);
    assert!(!input.complete);
    assert!(super::semantic::story(&extended).is_none());
}

#[test]
fn narrative_story_preserves_an_ordered_series_or_two_alternatives() {
    let choices = "İlk seçenek yerel aramayı kullanır. İkinci seçenek uzak dizini tarar.";
    let Node::Showcase { items, compare, .. } = super::semantic::story(choices).unwrap() else {
        panic!()
    };
    assert!(compare);
    assert_eq!(items.len(), 2);
    assert!(
        matches!(&items[1].view, Node::Card {children,..} if matches!(&children[0],Node::Text{text,..} if text=="İkinci seçenek uzak dizini tarar."))
    );
    let steps =
        "Önce ayarları dışarı aktar. Ardından yeni sürümü kur. Son olarak ayarları geri yükle.";
    let Node::Grid { children, .. } = super::semantic::story(steps).unwrap() else {
        panic!()
    };
    assert_eq!(children.len(), 3);
    for text in [
        "Güzel. Tamam.",
        "Bugün rüzgâr var. Ben yürüyüşe çıktım.",
        "Önce yükle. `Password`: deneme123. Sonra temizle.",
        "Birinci seçenek çabuk. Üçüncü seçenek uygun.",
    ] {
        assert!(super::semantic::story(text).is_none(), "{text}");
    }
}

#[gpui::test]
fn semantic_outcome_updates_the_open_brief_and_drops_stale_work(cx: &mut gpui::TestAppContext) {
    use crate::visuals::VisualView;
    use gpui::AppContext;
    let answer = "Kıyıda rüzgâr esiyor. Bağlantı gecikmesi arttı. Bağlantı gecikmesi önbellek kapasitesini etkiliyor. Önbellek kapasitesi azaldı.";
    let entity = cx.new(|cx| VisualView::media(text("Başlangıç"), cx));
    entity.update(cx, |v, cx| v.set_reading(answer.to_string(), cx));
    cx.run_until_parked();
    entity.update(cx, |v, cx| {
        assert_eq!(
            v.summary,
            "Bağlantı gecikmesi önbellek kapasitesini etkiliyor."
        );
        assert!(matches!(&v.tree, Some(Node::Text{text,..}) if text==&v.summary));
        v.set_reading("Yeni sonuç burada. Bir uyarı var.".into(), cx);
        v.set_reading("Son karar değişmedi.".into(), cx);
    });
    cx.run_until_parked();
    entity.update(cx, |v, _| assert_eq!(v.summary, "Son karar değişmedi."));
}

#[test]
fn ranking_preserves_failed_tests_and_a_warning_inside_a_procedure() {
    use super::{prose::Picks, semantic::digest};
    use crate::visuals::intelligence::{self, Layout, Plan};
    let input =
        Picks::for_ranking("İki test başarısız. Derleme tamamlandı. Derleme dosyaları hazır.")
            .unwrap();
    let misleading = Plan {
        primary: 1,
        related: vec![2],
        layout: Layout::Summary,
        on_device: true,
    };
    let result = digest(&input, &misleading).unwrap();
    assert!(result.summary.contains("İki test başarısız."));
    let lines = [
        "Önce yedek al.",
        "Sonra dosyayı değiştir.",
        "Son olarak dikkat et, silme geri alınamaz.",
    ];
    let input = Picks::for_ranking(&lines.join(" ")).unwrap();
    let result = digest(&input, &intelligence::quick(&input.lines).unwrap()).unwrap();
    let Node::Grid { children, .. } = result.tree else {
        panic!("steps should stay together")
    };
    assert_eq!(children.len(), lines.len());
    for (i, item) in children.iter().enumerate() {
        let Node::Card { children, .. } = item else {
            panic!()
        };
        let Node::Text { text, color, .. } = children.last().unwrap() else {
            panic!()
        };
        assert_eq!(text, lines[i]);
        assert_eq!(*color == ThemeColor::Warning, i == 2);
    }
    assert_eq!(result.summary, lines.join(" "));
}

#[test]
fn a_published_visual_can_be_narrated_without_sending_its_caption_or_path_to_the_model() {
    let input = super::prose::Picks::for_ranking(
        "İki tasarım hazır. Kareler farklı boyutlarda.\n\n![Kapak metni](visual:abcd)",
    )
    .unwrap();
    assert_eq!(
        input.lines,
        ["İki tasarım hazır.", "Kareler farklı boyutlarda."]
    );
    assert!(input.can_analyze);
    assert!(!input.complete);
    for tail in ["Parola: özel değer", "<think>gizli</think>", "`run`"] {
        let answer = format!("İki tasarım hazır. Kareler farklı boyutlarda.\n\n{tail}");
        assert!(
            !super::prose::Picks::for_ranking(&answer)
                .unwrap()
                .can_analyze
        );
    }
}
