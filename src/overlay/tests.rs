use super::*;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration as D;

const AREA: Area = Area {
    x: 10,
    y: 20,
    size: (800, 600),
};
type Surface = Rc<RefCell<Vec<(Size, u128, u128)>>>;

#[derive(Default)]
struct Desktop {
    messages: Vec<(u64, &'static str)>,
    ms: u64,
    select: u64,
    preparation: u64,
    show_delay: u64,
    moved: Option<Area>,
    stop: Option<u64>,
    change: Option<(u64, Option<(u32, u32)>)>,
    busy: Option<Key>,
    held: Vec<Key>,
    layer: bool,
    fail_create: bool,
    hidden: Option<u64>,
    fail_remove: bool,
    shown: Vec<(u64, Area)>,
    removed: Vec<u64>,
    frames: Surface,
}

impl Host for Desktop {
    type Target = (u32, u32);
    type Surface = Surface;
    fn report(&mut self, line: &'static str) -> Outcome {
        self.messages.push((self.ms, line));
        Ok(())
    }
    fn reserve(&mut self, key: Key) -> Outcome {
        if self.busy == Some(key) {
            return Err("занято");
        }
        self.held.push(key);
        Ok(())
    }
    fn release(&mut self, key: Key) -> Outcome {
        assert_eq!(self.held.pop(), Some(key));
        Ok(())
    }
    fn has_layer(&self) -> bool {
        self.layer
    }
    fn visible(&self, area: Area) -> bool {
        self.hidden != Some(self.ms) && self.shown.last().is_some_and(|(_, shown)| *shown == area)
    }
    fn now(&self) -> D {
        D::from_millis(self.ms)
    }
    fn wait(&mut self, _: D) {
        self.ms += 1;
    }
    fn poll(&mut self) -> Outcome<bool> {
        if self.stop == Some(self.ms) {
            return Err(STOP);
        }
        Ok(self.ms >= self.select)
    }
    fn foreground(&self) -> Option<(Self::Target, Area)> {
        let area = if self.ms < 500 {
            AREA
        } else {
            self.moved.unwrap_or(AREA)
        };
        let id = match self.change {
            Some((time, target)) if self.ms >= time => target?,
            _ => (1, 2),
        };
        Some((id, area))
    }
    fn create(&mut self, _: Area) -> Outcome<Surface> {
        self.layer = true;
        if self.fail_create {
            return Err("создание");
        }
        self.ms += self.preparation;
        Ok(self.frames.clone())
    }
    fn place(&mut self, area: Area) -> Outcome {
        self.shown.push((self.ms, area));
        self.ms += self.show_delay;
        Ok(())
    }
    fn remove(&mut self) -> bool {
        assert_eq!(self.held, [Key::Stop, Key::Select]);
        self.removed.push(self.ms);
        assert_eq!(Rc::strong_count(&self.frames), 1);
        self.layer = self.fail_remove;
        !self.layer
    }
}

struct Still;
impl Content<Surface> for Still {
    fn mount(&mut self, surface: &Surface, size: Size) -> Outcome {
        surface.borrow_mut().push((size, 0, 0));
        Ok(())
    }
    fn update(&mut self, _: Size, _: D) -> Outcome {
        Ok(())
    }
}

#[derive(Default)]
struct Animation(Surface);
impl Content<Surface> for Animation {
    fn mount(&mut self, surface: &Surface, size: Size) -> Outcome {
        self.0 = surface.clone();
        self.update(size, D::ZERO)
    }
    fn update(&mut self, size: Size, elapsed: D) -> Outcome {
        let ms = elapsed.as_millis();
        self.0.borrow_mut().push((size, ms, (ms / 100) % 4));
        Ok(())
    }
}

#[test]
fn repeated_selection_and_preparation_do_not_change_the_display_interval() {
    let mut host = Desktop {
        select: 29_999,
        preparation: 700,
        show_delay: 100,
        ..Default::default()
    };
    run(&mut host, Still).unwrap();
    assert_eq!(host.shown, [(30_699, AREA)]);
    assert_eq!(host.removed, [40_799]);
    assert_eq!(*host.frames.borrow(), [((800, 600), 0, 0)]);
}

#[test]
fn selection_at_timeout_is_too_late() {
    let mut host = Desktop {
        select: 30_000,
        ..Default::default()
    };
    assert!(run(&mut host, Still).is_err());
    assert_eq!(host.ms, 30_000);
    assert!(host.shown.is_empty() && host.removed.is_empty());
}

#[test]
fn interchangeable_animation_receives_elapsed_time_until_removal() {
    let mut host = Desktop {
        preparation: 400,
        ..Default::default()
    };
    run(&mut host, Animation::default()).unwrap();
    let frames = host.frames.borrow();
    assert_eq!(frames.first(), Some(&((800, 600), 0, 0)));
    assert!(frames.contains(&((800, 600), 5000, 2)));
    assert_eq!(frames.last(), Some(&((800, 600), 9999, 3)));
    assert_eq!(host.shown, [(400, AREA)]);
    assert_eq!(host.removed, [10_400]);
    assert_eq!(Rc::strong_count(&host.frames), 1);
}

#[test]
fn follows_physical_client_bounds_on_a_scaled_left_monitor() {
    let moved = Area {
        x: -1800,
        y: -50,
        size: (1200, 900),
    };
    let mut host = Desktop {
        moved: Some(moved),
        ..Default::default()
    };
    run(&mut host, Animation::default()).unwrap();
    assert_eq!(host.shown, [(0, AREA), (500, moved)]);
    assert!(host.frames.borrow().contains(&((1200, 900), 500, 1)));
}

#[test]
fn rejects_empty_inverted_and_overflowing_bounds() {
    assert_eq!(
        Area::from_corners(-1900, -40, -1100, 560).unwrap().size,
        (800, 600)
    );
    assert!(Area::from_corners(5, 0, 5, 1).is_none());
    assert!(Area::from_corners(0, 0, 1, -1).is_none());
    assert!(Area::from_corners(i32::MIN, 0, 1, 1).is_none());
    assert!(Area::from_corners(0, -1, 1, i32::MAX).is_none());
}

#[test]
fn stop_wins_before_or_with_selection_during_setup_and_at_deadline() {
    for (select, stop, shown) in [(2, 1, 0), (0, 0, 0), (0, 5, 0), (0, 6, 1), (0, 10_005, 1)] {
        let mut host = Desktop {
            select,
            preparation: 5,
            stop: Some(stop),
            ..Default::default()
        };
        assert!(run(&mut host, Still).unwrap_err().contains("стоп"));
        assert_eq!(host.ms, stop);
        assert_eq!(host.shown.len(), shown);
        assert_eq!(host.removed.len(), usize::from(stop >= 5));
    }
}

#[test]
fn focus_loss_minimization_or_target_replacement_never_transfers_the_layer() {
    for replacement in [None, Some((9, 2)), Some((1, 9))] {
        for at in [5, 10, 10_005] {
            let mut host = Desktop {
                preparation: 5,
                change: Some((at, replacement)),
                ..Default::default()
            };
            assert!(run(&mut host, Still).is_err());
            assert_eq!(host.shown.len(), usize::from(at > 5));
            assert_eq!(host.removed, [at]);
        }
    }
}

#[test]
fn partial_reservation_or_existing_layer_blocks_admission() {
    for mut host in [
        Desktop {
            busy: Some(Key::Stop),
            ..Default::default()
        },
        Desktop {
            busy: Some(Key::Select),
            ..Default::default()
        },
        Desktop {
            layer: true,
            ..Default::default()
        },
    ] {
        assert!(run(&mut host, Still).is_err());
        assert!(host.shown.is_empty() && host.removed.is_empty());
        assert!(host.held.is_empty());
    }
}

struct Broken {
    mount: bool,
}
impl Content<Surface> for Broken {
    fn mount(&mut self, _: &Surface, _: Size) -> Outcome {
        if self.mount {
            Err("монтаж")
        } else {
            Ok(())
        }
    }
    fn update(&mut self, _: Size, _: D) -> Outcome {
        Err("обновление")
    }
}

#[test]
fn every_partial_start_is_removed_once_before_unlocking() {
    for (create, mount, hidden, shows) in [
        (true, false, None, 0),
        (false, true, None, 0),
        (false, false, None, 1),
        (false, false, Some(0), 1),
        (false, false, Some(10_000), 1),
    ] {
        let mut host = Desktop {
            fail_create: create,
            hidden,
            ..Default::default()
        };
        let result = if hidden.is_some() {
            run(&mut host, Still)
        } else {
            run(&mut host, Broken { mount })
        };
        assert!(result.is_err());
        assert_eq!(host.shown.len(), shows);
        assert_eq!(host.removed, [hidden.unwrap_or(0)]);
        assert!(host.held.is_empty() && !host.layer);
    }
}

#[test]
fn removal_failure_overrides_timeout_stop_and_failed_start() {
    for (stop, fail_create) in [(None, false), (Some(5), false), (None, true)] {
        let mut host = Desktop {
            stop,
            fail_create,
            fail_remove: true,
            ..Default::default()
        };
        let error = run(&mut host, Still).unwrap_err();
        assert!(error.contains("Ошибка снятия") && error.contains("проверьте экран"));
        assert!(
            !host
                .messages
                .iter()
                .any(|(_, line)| line.contains("Завершено"))
        );
        assert_eq!(host.removed.len(), 1);
        assert!(host.held.is_empty());
        assert!(run(&mut host, Still).is_err());
        assert_eq!(host.removed.len(), 1);
    }
}

#[test]
fn operator_can_distinguish_waiting_technical_start_completion_and_interruption() {
    let mut host = Desktop {
        select: 3,
        preparation: 5,
        ..Default::default()
    };
    run(&mut host, Still).unwrap();
    let [(0, hint), (8, start), (10_008, end)] = host.messages[..] else {
        panic!("{:?}", host.messages);
    };
    for text in ["Ctrl+Alt+F8", "Ctrl+Alt+F9", "30"] {
        assert!(hint.contains(text));
    }
    assert!(start.contains("Технический старт") && start.contains("игрок"));
    assert!(end.contains("Завершено") && end.contains("снят"));

    let mut host = Desktop {
        stop: Some(50),
        ..Default::default()
    };
    assert!(run(&mut host, Still).unwrap_err().starts_with("Прервано"));
    assert_eq!(host.messages.len(), 2);
    let mut host = Desktop {
        select: 30_000,
        ..Default::default()
    };
    assert!(run(&mut host, Still).unwrap_err().starts_with("Отказ"));
    assert_eq!(host.messages.len(), 1);
}
