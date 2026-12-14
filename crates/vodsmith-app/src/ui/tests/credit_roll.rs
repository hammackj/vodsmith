//! Editor tests: a members export becomes a credit roll (frames
//! drawn in the background, one undo step), and a newer export updates only
//! that roll. Made-up names only.

use egui::Key;
use vodsmith_core::model::{Clip, ClipContent};

use super::Editor;

fn csv(dir: &std::path::Path, name: &str, members: &[(&str, &str, &str)]) -> std::path::PathBuf {
    let mut text = String::from(
        "Member,Link to profile,Current level,Total time on level (months),\
         Total time as member (months),Last update,Last update timestamp,\
         Price version timestamp,Price\n",
    );
    for (n, tier, price) in members {
        text.push_str(&format!(
            "{n},https://example.invalid,{tier},1,1,Joined,0,0,{price}\n"
        ));
    }
    let p = dir.join(name);
    std::fs::write(&p, text).unwrap();
    p
}

fn roll_clip(ed: &Editor) -> Option<Clip> {
    ed.project()
        .clips
        .iter()
        .find(|c| matches!(&c.content, ClipContent::Image { roll: Some(_), .. }))
        .cloned()
}

fn names(c: &Clip) -> Vec<String> {
    let ClipContent::Image { roll: Some(r), .. } = &c.content else {
        panic!("not a roll")
    };
    r.block.lines.iter().map(|l| l.text.clone()).collect()
}

fn build(ed: &mut Editor, csv: std::path::PathBuf) {
    ed.app_mut().credit_roll_from_for_test(csv);
    ed.frames(2);
    ed.settle_media("the roll is drawn and placed", |a| !a.credit_roll_busy());
    ed.frames(2);
}

#[test]
fn a_members_export_becomes_a_roll_and_a_newer_one_updates_only_the_roll() {
    let Some(mut ed) = Editor::with_recording() else {
        return;
    };
    ed.frames(2);
    let t = tempfile::tempdir().unwrap();
    let before = ed.project().clips.clone();
    build(
        &mut ed,
        csv(
            t.path(),
            "Your members Oct.csv",
            &[
                ("Zed Example", "Member", "$4.99"),
                ("Amy Example", "Member", "$4.99"),
                ("Bo Example", "Small", "$0.99"),
            ],
        ),
    );
    let c = roll_clip(&ed).expect("a credit roll was added");
    assert_eq!(
        names(&c),
        [
            "THANK YOU TO OUR MEMBERS",
            "\u{2014}  MEMBER  \u{2014}",
            "Amy Example",
            "Zed Example",
            "\u{2014}  SMALL  \u{2014}",
            "Bo Example",
        ]
    );
    let fps = ed.project().settings.fps;
    assert_eq!(
        c.duration,
        fps.snap(vodsmith_core::time::Ns(30_000_000_000))
    );
    let ClipContent::Image {
        image,
        roll: Some(r),
        ..
    } = &c.content
    else {
        unreachable!()
    };
    assert!(image.ends_with("/%05d.png"));
    let dir = std::path::Path::new(image).parent().unwrap();
    assert!(dir.join("00000.png").is_file());
    assert!(
        dir.join(format!("{:05}.png", r.frames - 1)).is_file(),
        "every frame"
    );
    // One undo step.
    ed.ctrl(Key::Z);
    assert!(roll_clip(&ed).is_none());
    assert_eq!(ed.project().clips, before);
    ed.ctrl_shift(Key::Z);
    let c = roll_clip(&ed).expect("redone");

    // A newer export: only the roll changes.
    let others: Vec<Clip> = ed
        .project()
        .clips
        .iter()
        .filter(|x| x.id != c.id)
        .cloned()
        .collect();
    build(
        &mut ed,
        csv(
            t.path(),
            "Your members Nov.csv",
            &[
                ("Cy Example", "Member", "$4.99"),
                ("Amy Example", "Member", "$4.99"),
            ],
        ),
    );
    let updated = roll_clip(&ed).expect("still a roll");
    assert_eq!(updated.id, c.id, "the same clip");
    assert_eq!(
        names(&updated)[2..],
        ["Amy Example".to_string(), "Cy Example".to_string()]
    );
    let now: Vec<Clip> = ed
        .project()
        .clips
        .iter()
        .filter(|x| x.id != c.id)
        .cloned()
        .collect();
    assert_eq!(now, others, "nothing else changed");
    ed.ctrl(Key::Z);
    assert_eq!(
        names(&roll_clip(&ed).unwrap()),
        names(&c),
        "undo brings the old roll back"
    );
}
