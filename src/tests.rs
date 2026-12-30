//! Проверки, которым нужна настоящая Windows: сеть, распознавание текста, запись.

use crate::api::{self, Access, Event, Part};
use crate::config::Service;
use crate::draw::Canvas;
use crate::util::rect;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// Отвечает на один запрос заготовленными кусками и возвращает сам запрос.
fn serve(chunks: Vec<&'static str>, pause: Duration) -> (String, std::thread::JoinHandle<String>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://127.0.0.1:{}", l.local_addr().unwrap().port());
    let h = std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        let req = read_request(&mut s);
        for c in chunks {
            if s.write_all(c.as_bytes()).is_err() {
                break;
            }
            let _ = s.flush();
            std::thread::sleep(pause);
        }
        req
    });
    (url, h)
}

fn read_request(s: &mut TcpStream) -> String {
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut all = Vec::new();
    let mut b = [0u8; 65536];
    loop {
        let text = String::from_utf8_lossy(&all).into_owned();
        if let Some(i) = text.find("\r\n\r\n") {
            let len = text
                .lines()
                .find_map(|l| {
                    l.to_ascii_lowercase()
                        .strip_prefix("content-length: ")
                        .map(String::from)
                })
                .map_or(0, |n| n.trim().parse::<usize>().unwrap());
            if all.len() >= i + 4 + len {
                return text;
            }
        }
        match s.read(&mut b) {
            Ok(0) | Err(_) => return text,
            Ok(n) => all.extend_from_slice(&b[..n]),
        }
    }
}

fn access(service: Service, url: &str) -> Access {
    Access {
        service,
        url: url.into(),
        model: "claude-opus-5-6".into(),
        key: "test-key".into(),
    }
}

const OK: &str = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";

#[test]
fn answer_arrives_piece_by_piece() {
    let (url, server) = serve(
        vec![
            OK,
            "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"раз\"}}\n\n",
            "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\" два\"}}\n\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"}}\n\n",
        ],
        Duration::from_millis(200),
    );
    let start = Instant::now();
    let mut got = vec![];
    api::ask(
        &access(Service::Claude, &url),
        "system text",
        &[Part::Png(vec![1, 2, 3])],
        &AtomicBool::new(false),
        &mut |e| got.push((start.elapsed(), e)),
    );
    let events: Vec<_> = got.iter().map(|g| &g.1).collect();
    assert_eq!(
        events,
        [
            &Event::Text("раз".into()),
            &Event::Text(" два".into()),
            &Event::Done(false)
        ]
    );
    // Первый кусок должен прийти раньше, чем сервер закончил отвечать.
    assert!(got[1].0 - got[0].0 > Duration::from_millis(100), "{got:?}");
    let req = server.join().unwrap();
    assert!(req.starts_with("POST /v1/messages HTTP/1.1"), "{req}");
    assert!(req.contains("x-api-key: test-key"));
    assert!(req.contains("anthropic-version: 2026-10-21"));
    let body: serde_json::Value =
        serde_json::from_str(req.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(body["system"], "system text");
}

fn failure(service: Service, reply: &'static str) -> String {
    let (url, _) = serve(vec![reply], Duration::ZERO);
    let mut got = vec![];
    api::ask(
        &access(service, &url),
        "s",
        &[],
        &AtomicBool::new(false),
        &mut |e| got.push(e),
    );
    match &got[..] {
        [Event::Fail(s, _)] => s.clone(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn errors_are_explained() {
    let s = failure(
        Service::Claude,
        "HTTP/1.1 401 Unauthorized\r\nConnection: close\r\n\r\n{\"type\":\"error\",\"error\":{\"message\":\"invalid x-api-key\"}}",
    );
    assert!(s.contains("HTTP 401: invalid x-api-key"), "{s}");
    let s = failure(
        Service::OpenAi,
        "HTTP/1.1 429 Too Many Requests\r\nConnection: close\r\n\r\n[{\"error\":{\"message\":\"quota\"}}]",
    );
    assert!(s.contains("HTTP 429: quota"), "{s}");
    // Соединение закрылось на середине ответа.
    failure(Service::Claude, OK);
}

#[test]
fn key_is_not_carried_to_another_server() {
    let trap = TcpListener::bind("127.0.0.1:0").unwrap();
    trap.set_nonblocking(true).unwrap();
    let to = format!(
        "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://127.0.0.1:{}/v1/messages\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        trap.local_addr().unwrap().port()
    );
    let s = failure(Service::Claude, Box::leak(to.into_boxed_str()));
    assert!(s.contains("307"), "{s}");
    std::thread::sleep(Duration::from_millis(200));
    assert!(trap.accept().is_err(), "redirect was followed");
}

#[test]
fn unreachable_server_fails_and_cancel_is_silent() {
    let port = {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let a = access(Service::OpenAi, &format!("http://127.0.0.1:{port}"));
    let mut got = vec![];
    api::ask(&a, "s", &[], &AtomicBool::new(false), &mut |e| got.push(e));
    assert!(matches!(&got[..], [Event::Fail(_, true)]), "{got:?}");
    got.clear();
    api::ask(&a, "s", &[], &AtomicBool::new(true), &mut |e| got.push(e));
    assert!(got.is_empty(), "{got:?}");
}

#[test]
fn model_list_is_read() {
    let (url, server) = serve(
        vec![
            "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{\"data\":[{\"id\":\"a\"},{\"id\":\"b\"}]}",
        ],
        Duration::ZERO,
    );
    assert_eq!(
        api::models(&access(Service::Claude, &url)).unwrap(),
        ["a", "b"]
    );
    assert!(
        server
            .join()
            .unwrap()
            .starts_with("GET /v1/models?limit=1000 HTTP/1.1")
    );
}

/// Отвечает по очереди заготовленными ответами и возвращает все запросы.
fn serve_all(replies: Vec<String>) -> (String, std::thread::JoinHandle<Vec<String>>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://127.0.0.1:{}/v1", l.local_addr().unwrap().port());
    let h = std::thread::spawn(move || {
        replies
            .into_iter()
            .map(|r| {
                let (mut s, _) = l.accept().unwrap();
                let req = read_request(&mut s);
                let _ = s.write_all(r.as_bytes());
                req
            })
            .collect()
    });
    (url, h)
}

#[test]
fn check_tells_whether_the_model_sees_pictures() {
    let says = |s: &str| {
        format!(
            "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{{\"choices\":[{{\"message\":{{\"content\":\"{s}\"}}}}]}}"
        )
    };
    let fails = |code: &str, s: &str| {
        format!("HTTP/1.1 {code}\r\nConnection: close\r\n\r\n{{\"error\":{{\"message\":\"{s}\"}}}}")
    };
    let no_pictures = fails(
        "404 Not Found",
        "No endpoints found that support image input",
    );
    let picture = crate::settings::number_picture("4827").unwrap();
    for (replies, want) in [
        (vec![says("It is 4 827.")], Ok(true)),
        // Сервер выбросил картинку, и модель честно призналась или угадывала.
        (vec![says("NONE")], Ok(false)),
        (vec![says("1234")], Ok(false)),
        (vec![no_pictures.clone(), says("OK")], Ok(false)),
        (
            vec![no_pictures, fails("404 Not Found", "no such model")],
            Err("no such model"),
        ),
        (vec![fails("401 Unauthorized", "bad key")], Err("bad key")),
        (vec![fails("429 Too Many", "slow down")], Err("slow down")),
    ] {
        let n = replies.len();
        let (url, server) = serve_all(replies);
        let got = api::sees(&access(Service::OpenRouter, &url), picture.clone(), "4827");
        match (&got, want) {
            (Ok(a), Ok(b)) => assert_eq!(*a, b),
            (Err(a), Err(b)) => assert!(a.contains(b), "{a}"),
            _ => panic!("{got:?} instead of {want:?}"),
        }
        let asked = server.join().unwrap();
        assert!(asked[0].contains("data:image/png;base64,"));
        assert!(n == 1 || !asked[1].contains("image_url"));
    }
}

#[test]
fn number_in_the_check_picture_is_readable() {
    let png = crate::settings::number_picture("4827").unwrap();
    let mut r = png::Decoder::new(std::io::Cursor::new(png))
        .read_info()
        .unwrap();
    let mut px = vec![0; r.output_buffer_size().unwrap()];
    let info = r.next_frame(&mut px).unwrap();
    let step = px.len() / (info.width * info.height) as usize;
    let bgra = px.chunks_exact(step).flat_map(|p| [p[0], p[0], p[0], 255]);
    let shot = crate::shot::Shot::new(info.width as i32, info.height as i32, bgra.collect());
    if let Some(text) = crate::ocr::recognize(&shot, None).unwrap() {
        assert!(text.replace(' ', "").contains("4827"), "{text}");
    }
}

fn text_picture(lines: &[&str]) -> crate::shot::Shot {
    let mut c = Canvas::new(520, 40 * lines.len() as i32 + 30).unwrap();
    let all = rect(0, 0, c.w, c.h);
    c.pix().fill(&all, 0xffffff);
    let fonts = crate::draw::Fonts::new(144);
    for (i, s) in lines.iter().enumerate() {
        let r = rect(20, 15 + 40 * i as i32, 480, 40);
        c.text(s, &r, fonts.ui, 0x101010, Default::default());
    }
    c.crop(&all).unwrap()
}

#[test]
fn recognizes_text_in_installed_languages() {
    let have: Vec<String> = crate::ocr::languages().into_iter().map(|l| l.0).collect();
    let has = |p: &str| have.iter().any(|t| t.starts_with(p));
    for (lang, line) in [
        ("en", "Hello world, this is a test"),
        ("ru", "Привет, это проверка текста"),
        ("zh", "你好，今天天气很好"),
    ] {
        if !has(lang) {
            continue;
        }
        let got = crate::ocr::recognize(&text_picture(&[line]), None)
            .unwrap()
            .unwrap();
        let clean = |s: &str| {
            s.chars()
                .filter(|c| c.is_alphanumeric())
                .collect::<String>()
        };
        assert_eq!(clean(&got), clean(line), "{lang}: {got}");
    }
}

#[test]
fn records_video_that_opens() {
    use crate::animate::Scene;
    use crate::clip::{Clip, Reader, export};
    use crate::edit::{Mark, Tool};
    use crate::record::{Kind, Recorder};
    let dir = std::env::temp_dir().join(format!("supersnipping-video-{}", std::process::id()));
    let go = AtomicBool::new(false);
    for kind in [Kind::Mp4, Kind::Gif] {
        let (tx, rx) = std::sync::mpsc::channel();
        let area = rect(100, 100, 321, 201);
        let r = Recorder::start(
            area,
            kind,
            dir.clone(),
            None,
            Default::default(),
            move |r| {
                assert!(tx.send(r).is_ok());
            },
        );
        // Кодировщик загружается до секунды, а рядом с другими тестами и дольше. Считаем время
        // от первого кадра, как и сама программа.
        let begin = Instant::now();
        while r.started.get().is_none() && begin.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(1200));
        assert!(r.active());
        r.stop();
        let f = rx.recv_timeout(Duration::from_secs(20)).unwrap().unwrap();
        assert!(!f.limit);
        let secs = f.clip.length.as_secs_f64();
        assert!((0.5..3.0).contains(&secs), "{secs}");
        let clip = Arc::new(f.clip);
        assert!(
            Reader::open(clip.clone())
                .unwrap()
                .next()
                .unwrap()
                .is_some()
        );
        let mut m = Mark::new(Tool::Arrow, 0x00e5ff, 1.0, true, (20.0, 20.0));
        m.extend((200.0, 120.0), false);
        for marks in [vec![], vec![m]] {
            let drawn = !marks.is_empty();
            let to = dir.join(format!("out.{}", kind.ext()));
            export(&clip, &Scene::steady(marks), None, &to, &go, &|_| {}).unwrap();
            assert!(std::fs::metadata(&to).unwrap().len() > 500);
            if kind == Kind::Mp4 {
                // Стрелка попала в сам файл, а не только в окно.
                let copy = dir.join("copy.tmp");
                std::fs::copy(&to, &copy).unwrap();
                let made = Clip::movie(copy, clip.length, clip.poster.clone());
                let mut r = Reader::open(Arc::new(made)).unwrap();
                r.next().unwrap().unwrap();
                let cyan = |p: &[u8]| p[0] > 200 && p[1] > 180 && p[2] < 90;
                let n = r.frame().px.chunks_exact(4).filter(|p| cyan(p)).count();
                assert_eq!(n > 200, drawn, "{n}");
                let (w, h, end) = crate::record::probe(&to).unwrap();
                assert_eq!((w, h), (320, 200));
                assert!((end - secs).abs() < 0.3, "{end} vs {secs}");
            }
        }
    }
    let left: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().collect();
    assert_eq!(left.len(), 2, "temporary recordings must be gone: {left:?}");
    let _ = std::fs::remove_dir_all(dir);
}

/// Декодер дополняет кадр до размеров, кратных 16: лишнее не должно попадать в картинку.
#[test]
fn movies_of_any_size_are_read_straight() {
    use crate::clip::tests::temp;
    use crate::clip::{Clip, Reader};
    use crate::record::{Media, Mp4Out};
    use crate::shot::Shot;
    let ms = Duration::from_millis;
    for (w, h) in [
        (240, 160),
        (250, 162),
        (322, 202),
        (1400, 400),
        (1024, 576),
        (1366, 768),
    ] {
        // Плавные переходы в обе стороны и яркий угол: видно и сдвиг строк, и переворот.
        let mut s = Shot::new(w, h, vec![0; (w * h * 4) as usize]);
        for (i, p) in s.px.chunks_exact_mut(4).enumerate() {
            let (x, y) = (i as i32 % w, i as i32 / w);
            let c = if x < w / 5 && y < h / 5 { 255 } else { 0 };
            p.copy_from_slice(&[(x * 200 / w) as u8, (y * 200 / h) as u8, c, 255]);
        }
        let path = temp(&format!("size-{w}.tmp"));
        {
            let _media = Media::start().unwrap();
            let mut out = Mp4Out::new(&path, w, h).unwrap();
            for i in 0..12 {
                out.add(&s.px, ms(33 * i)).unwrap();
            }
            out.finish().unwrap();
        }
        let clip = Arc::new(Clip::movie(path, ms(400), s.clone()));
        let mut r = Reader::open(clip).unwrap();
        // Настоящие размеры декодер может сообщить и посреди записи, поэтому важен каждый кадр.
        let mut n = 0;
        while r.next().unwrap().is_some() {
            n += 1;
            let f = r.frame();
            assert_eq!((f.w, f.h), (w, h));
            let sum: u64 =
                f.px.iter()
                    .zip(&s.px)
                    .map(|(a, b)| a.abs_diff(*b) as u64)
                    .sum();
            let off = sum as f64 / s.px.len() as f64;
            assert!(off < 4.0, "{w}x{h}, frame {n}: {off}");
        }
        assert!(n > 9, "{n}");
    }
}

/// Видео читается не перевёрнутым, в тех же цветах и с любого места.
#[test]
fn movie_frames_match_what_was_written() {
    use crate::clip::tests::{picture, temp};
    use crate::clip::{Clip, Reader};
    use crate::record::{Media, Mp4Out};
    let path = temp("movie.tmp");
    let ms = Duration::from_millis;
    {
        let _media = Media::start().unwrap();
        let mut out = Mp4Out::new(&path, 240, 160).unwrap();
        for i in 0..60 {
            out.add(&picture(i / 6).px, ms(1000 * i as u64 / 30))
                .unwrap();
        }
        out.finish().unwrap();
    }
    let clip = Arc::new(Clip::movie(path, ms(2000), picture(0)));
    let mut r = Reader::open(clip.clone()).unwrap();
    // Среднее отличие яркости: сжатие немного меняет цвета, но не картинку.
    let off = |a: &crate::shot::Shot, i: i32| {
        let b = picture(i);
        let sum: u64 =
            a.px.iter()
                .zip(&b.px)
                .map(|(a, b)| a.abs_diff(*b) as u64)
                .sum();
        sum as f64 / a.px.len() as f64
    };
    let mut n = 0;
    while let Some(t) = r.next().unwrap() {
        let i = (t.as_millis() as i32 + 5) / 200;
        assert!(off(r.frame(), i) < 8.0, "{t:?}: {}", off(r.frame(), i));
        n += 1;
    }
    assert!((58..=60).contains(&n), "{n}");
    for at in [1500, 100, 1900, 700] {
        r.seek(ms(at)).unwrap();
        let i = at as i32 / 200;
        assert!(off(r.frame(), i) < 8.0, "seek {at}: {}", off(r.frame(), i));
    }
    // Элемент находится и на сжатом видео.
    let mut m = crate::edit::Mark::new(crate::edit::Tool::Arrow, 0, 1.0, false, (120.0, 30.0));
    m.extend((40.0, 60.0), false);
    let t = crate::track::follow(&clip, &m, 1, ms(50), &AtomicBool::new(false))
        .unwrap()
        .expect("the element is there");
    assert_eq!(t.at(ms(1900)), Some((36, 18)));
}

#[test]
fn cancel_stops_a_running_answer() {
    let (url, _server) = serve(
        vec![
            OK,
            "data: {\"type\":\"ping\"}\n\n",
            ": 1\n",
            ": 2\n",
            ": 3\n",
            ": 4\n",
        ],
        Duration::from_millis(100),
    );
    let cancel = Arc::new(AtomicBool::new(false));
    let c = cancel.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(150));
        c.store(true, Relaxed);
    });
    let mut got = vec![];
    api::ask(
        &access(Service::Claude, &url),
        "s",
        &[],
        &cancel,
        &mut |e| got.push(e),
    );
    assert!(got.is_empty(), "{got:?}");
}

/// Замер для больших экранов: `cargo test --release -- --ignored --nocapture speed_on_4k`.
#[test]
#[ignore]
fn speed_on_4k() {
    use crate::edit::{Mark, Tool, compose};
    let shot = crate::shot::Shot::new(3840, 2160, [40, 44, 52, 255].repeat(3840 * 2160));
    let time = |name: &str, f: &mut dyn FnMut()| {
        let t = Instant::now();
        f();
        println!("{name}: {} ms", t.elapsed().as_millis());
    };
    let mark = |tool| {
        let mut m = Mark::new(tool, 0x00e5ff, 2.75, true, (100.0, 100.0));
        m.extend((3700.0, 2000.0), false);
        m
    };
    let marks: Vec<Mark> = [Tool::Arrow, Tool::Oval, Tool::Rect].map(mark).to_vec();
    for m in &marks {
        time(&format!("{:?} at full size", m.tool), &mut || {
            compose(&shot, std::slice::from_ref(m));
        });
    }
    let (w, h) = (1600, 900);
    let small = shot.resized(w, h);
    let scaled: Vec<Mark> = marks
        .iter()
        .map(|m| m.scaled(w as f32 / 3840.0, h as f32 / 2160.0))
        .collect();
    time(
        "one mouse move or animation frame in the window",
        &mut || {
            compose(&small, &scaled);
        },
    );
    time("PNG for the clipboard", &mut || {
        shot.png().unwrap();
    });
}

/// Сколько занимает работа с большой записью. Запускается отдельно, вместе с `--release`.
#[test]
#[ignore]
fn speed_of_a_big_movie() {
    use crate::clip::tests::temp;
    use crate::clip::{Clip, Reader, export};
    use crate::edit::{Mark, Tool};
    use crate::record::{Media, Mp4Out};
    let (w, h) = (1890, 990);
    let ms = Duration::from_millis;
    // Пёстрый неподвижный фон, как фотография на рабочем столе, и движущийся элемент.
    let mut back = vec![0u8; (w * h * 4) as usize];
    for (i, p) in back.chunks_exact_mut(4).enumerate() {
        let (x, y) = ((i as i32 % w) as f32, (i as i32 / w) as f32);
        let v = 110.0 + 50.0 * (x / 23.0).sin() * (y / 17.0).cos() + 40.0 * ((x + y) / 7.0).sin();
        p.copy_from_slice(&[v as u8, (v * 0.8) as u8, (v * 0.5) as u8, 255]);
    }
    let path = temp("big.tmp");
    let start = Instant::now();
    let mut poster = None;
    {
        let _media = Media::start().unwrap();
        let mut out = Mp4Out::new(&path, w, h).unwrap();
        for i in 0..180 {
            let mut px = back.clone();
            for y in 0..50 {
                for x in 0..80 {
                    let at = (((y + 300) * w + x + 200 + i * 5) * 4) as usize;
                    let c = if (x / 9 + y / 7) % 2 == 0 { 255 } else { 20 };
                    px[at..at + 4].copy_from_slice(&[c, c, 250, 255]);
                }
            }
            out.add(&px, ms(1000 * i as u64 / 30)).unwrap();
            poster.get_or_insert(px);
        }
        out.finish().unwrap();
    }
    println!("write {:?}", start.elapsed());
    let poster = crate::shot::Shot::new(w, h, poster.unwrap());
    let clip = Arc::new(Clip::movie(path, ms(6000), poster));
    let start = Instant::now();
    let mut r = Reader::open(clip.clone()).unwrap();
    while r.next().unwrap().is_some() {}
    println!("read {:?}", start.elapsed());
    let mut m = Mark::new(Tool::Arrow, 0x00e5ff, 2.0, false, (100.0, 450.0));
    m.extend((230.0, 330.0), false);
    let go = AtomicBool::new(false);
    let start = Instant::now();
    let t = crate::track::follow(&clip, &m, 1, ms(0), &go)
        .unwrap()
        .unwrap();
    println!("follow {:?}, ends at {:?}", start.elapsed(), t.at(ms(5900)));
    let t = Arc::new(t);
    assert!(m.stick(1, ms(0), Some(t.clone())) && m.stick(0, ms(0), Some(t)));
    let start = Instant::now();
    let scene = crate::animate::Scene::steady(vec![m]);
    export(&clip, &scene, None, &temp("big-out.tmp"), &go, &|_| {}).unwrap();
    println!("export {:?}", start.elapsed());
}

/// Весь путь перевода без интернета: снимок, распознавание, загрузка модели, перевод. Нужны
/// настоящие модели: `SUPERSNIPPING_TEST_MIRROR` указывает папку с файлами из `res/models.txt`.
#[test]
fn picture_is_translated_offline() {
    use crate::api::Offer;
    use crate::config::Config;
    use crate::translate::{Order, Task, run};
    let Ok(mirror) = std::env::var("SUPERSNIPPING_TEST_MIRROR") else {
        return;
    };
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://127.0.0.1:{}", l.local_addr().unwrap().port());
    std::thread::spawn(move || {
        for s in l.incoming() {
            let mut s = s.unwrap();
            let req = read_request(&mut s);
            let name = req.split(' ').nth(1).unwrap().trim_start_matches('/');
            let d = std::fs::read(std::path::Path::new(&mirror).join(name)).unwrap();
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                d.len()
            );
            let _ = s.write_all(head.as_bytes()).and_then(|_| s.write_all(&d));
        }
    });
    // Остальные тесты эту переменную не читают.
    unsafe { std::env::set_var("SUPERSNIPPING_MODELS", &url) };
    crate::local::remove_all().unwrap();
    let picture = |lines: &[&str]| Arc::new(text_picture(lines));
    let go = |task, auto_download, approved| {
        let o = Order {
            cfg: Config {
                language: "ru".into(),
                auto_download,
                ..Default::default()
            },
            task,
            tag: None,
            approved,
            gone: Arc::default(),
        };
        let mut got = vec![];
        run(&o, &AtomicBool::new(false), &mut |e| got.push(e));
        got
    };
    let text = |ev: &[Event]| -> String {
        let t = ev.iter().filter_map(|e| match e {
            Event::Text(s) => Some(s.as_str()),
            _ => None,
        });
        t.collect()
    };
    let first = ["Settings", "Your order has been shipped"];
    // Без разрешения ничего не загружается.
    let ev = go(Task::Snip(picture(&first)), false, false);
    assert!(ev.contains(&Event::Offer(Offer::Download)), "{ev:?}");
    assert!(crate::local::installed().0.is_empty());
    let ev = go(Task::Snip(picture(&first)), false, true);
    assert_eq!(ev.last(), Some(&Event::Done(false)), "{ev:?}");
    assert!(
        ev.iter()
            .any(|e| matches!(e, Event::Status(s) if s.contains("100 %")))
    );
    let got = text(&ev);
    assert!(
        got.starts_with("Настройки\n") && got.contains("заказ"),
        "{got}"
    );
    assert_eq!(crate::local::installed().0, [("en", "ru")]);
    // Второй раз модель уже на месте, а в закреплённой области переводится только новое.
    let second = [
        "Settings",
        "Your order has been shipped",
        "The disk is full",
    ];
    let start = Instant::now();
    let ev = go(
        Task::Area(Some(picture(&first)), picture(&second), vec![]),
        true,
        false,
    );
    let got = text(&ev);
    assert!(got.contains("иск") && !got.contains("Настройки"), "{got}");
    println!("two snips read and translated in {:?}", start.elapsed());
    let ev = go(
        Task::Area(Some(picture(&second)), picture(&second), vec![]),
        true,
        false,
    );
    assert_eq!(ev.last(), Some(&Event::Done(false)));
    assert_eq!(text(&ev), "");
    // Сменились только часы: это не новое сообщение и не ошибка.
    let (old, new) = (picture(&["12:45"]), picture(&["12:46"]));
    let ev = go(Task::Area(Some(old), new.clone(), vec![]), true, false);
    assert_eq!(
        (ev.last(), text(&ev).as_str()),
        (Some(&Event::Done(false)), "")
    );
    let ev = go(Task::Snip(new), true, false);
    assert_eq!(ev.last(), Some(&Event::Done(false)));
    assert!(text(&ev).contains("46"), "{ev:?}");
    // Русский текст переводить на русский не нужно.
    if crate::ocr::languages()
        .iter()
        .any(|l| l.0.starts_with("ru"))
    {
        let ev = go(Task::Snip(picture(&["Привет, это проверка"])), true, false);
        assert_eq!(ev.last(), Some(&Event::Same), "{ev:?}");
    }
    crate::local::remove_all().unwrap();
    assert!(crate::local::installed().0.is_empty());
}

/// Переводит на месте все PNG из папки `SUPERSNIPPING_TEST_PLACE\in` и кладёт результат в `out`.
/// Нужны и модели: `SUPERSNIPPING_TEST_MODELS`. Смотреть на результат нужно глазами.
#[test]
#[ignore]
fn samples_are_translated_in_place() {
    use crate::{inplace, language, local, ocr};
    let dir = std::path::PathBuf::from(std::env::var("SUPERSNIPPING_TEST_PLACE").unwrap());
    let root = std::path::PathBuf::from(std::env::var("SUPERSNIPPING_TEST_MODELS").unwrap());
    let to = std::env::var("SUPERSNIPPING_TEST_TO").unwrap_or("uk".into());
    let go = AtomicBool::new(false);
    let one = |p: std::path::PathBuf| {
        let shot = png_picture(&p);
        let a = Instant::now();
        let lines = ocr::read(&shot, None).unwrap().unwrap();
        for l in &lines {
            println!(
                "      [{}]",
                l.words
                    .iter()
                    .map(|w| w.text.as_str())
                    .collect::<Vec<_>>()
                    .join("|")
            );
        }
        let read = a.elapsed();
        let blocks = inplace::find(&lines, &shot);
        let all: Vec<&str> = blocks.iter().map(|b| b.text.as_str()).collect();
        let from = language::guess(&all.join("\n")).unwrap_or("en");
        let tr = local::Translator::load_from(&root, &local::route(from, &to).unwrap()).unwrap();
        let a = Instant::now();
        let texts: Vec<_> = blocks
            .into_iter()
            .map(|b| {
                let s = tr.translate(&b.text, &go).unwrap();
                println!("  {} | {s}", b.text);
                let s = inplace::worth(&b.text, &s);
                (b, s)
            })
            .collect();
        let translated = a.elapsed();
        let a = Instant::now();
        let out = inplace::draw(&shot, &texts).unwrap();
        println!(
            "{:?} {from}: read {read:?}, translate {translated:?}, draw {:?}",
            p.file_name().unwrap(),
            a.elapsed()
        );
        let name = format!("{}-{to}.png", p.file_stem().unwrap().to_string_lossy());
        out.save(&dir.join("out").join(name), 100).unwrap();
    };
    std::thread::scope(|s| {
        for f in std::fs::read_dir(dir.join("in")).unwrap() {
            let p = f.unwrap().path();
            s.spawn(|| one(p));
        }
    });
}

/// Сколько занимает само рисование: переводом служит чуть удлинённый оригинал.
#[test]
#[ignore]
fn speed_in_place() {
    use crate::{inplace, ocr};
    let dir = std::path::PathBuf::from(std::env::var("SUPERSNIPPING_TEST_PLACE").unwrap());
    for f in std::fs::read_dir(dir.join("in")).unwrap() {
        let p = f.unwrap().path();
        let shot = png_picture(&p);
        let a = Instant::now();
        let lines = ocr::read(&shot, None).unwrap().unwrap();
        let read = a.elapsed();
        let a = Instant::now();
        let longer = |s: &str| s.replace('e', "ещ");
        let texts: Vec<_> = inplace::find(&lines, &shot)
            .into_iter()
            .map(|b| {
                let s = longer(&b.text);
                (b, Some(s))
            })
            .collect();
        let found = a.elapsed();
        let a = Instant::now();
        inplace::draw(&shot, &texts).unwrap();
        println!(
            "{:?} {}x{}: {} blocks, read {read:?}, find {found:?}, draw {:?}",
            p.file_name().unwrap(),
            shot.w,
            shot.h,
            texts.len(),
            a.elapsed()
        );
    }
}

fn png_picture(p: &std::path::Path) -> crate::shot::Shot {
    png(std::fs::File::open(p).unwrap())
}

pub fn png(f: std::fs::File) -> crate::shot::Shot {
    let f = std::io::BufReader::new(f);
    let mut r = png::Decoder::new(f).read_info().unwrap();
    let mut b = vec![0; r.output_buffer_size().unwrap()];
    let i = r.next_frame(&mut b).unwrap();
    let n = i.color_type.samples();
    let px = b[..i.buffer_size()]
        .chunks_exact(n)
        .flat_map(|p| [p[2], p[1], p[0], 255])
        .collect();
    crate::shot::Shot::new(i.width as i32, i.height as i32, px)
}
