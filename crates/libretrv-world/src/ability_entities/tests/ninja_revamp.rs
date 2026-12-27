//! The Neon Ninja's revamp by its own data file (data/revamps/neonninja.yaml), on made-up prefabs
//! at the paths it names: the energy swords' ramp.

use libretrv_content::revamp::{NeonNinja, Revamp};

use super::*;

const BLADE: &str = "abilities/neonninja/revamp/energy_blade_effect_shoot";
const SWORD: &str = "abilities/neonninja/revamp/energy_blade_effect_bullet";

fn numbers() -> NeonNinja {
    let ninja = Revamp::of_class("neonninja").unwrap();
    ninja.numbers().unwrap()
}

/// Alice (session 1), a ninja of the revamp with 100 physical damage who stands at the hub's
/// spawn, and session 2, which bears the mobs, away from it all.
fn ninja() -> (Rig, EntityId) {
    let mut blade = piercer(30.0, 0.8);
    blade.path = BLADE.into();
    if let UseKind::Shooter(shooter) = &mut blade.kind {
        shooter.bullets = vec![SWORD.into()];
    }
    let prefabs = vec![projectile(SWORD, 0x40F, None, hit(100, ""), 0.0)];
    let mut rig = Rig::with_content(vec![blade], prefabs, |content| {
        let ninja = Revamp::of_class("neonninja").unwrap();
        content.with_revamps(vec![Arc::clone(ninja)]).unwrap()
    });
    let alice = rig.join_armed(1, |mut seed| {
        seed.base_stats[PHYSICAL_DAMAGE] = 100.0;
        seed.base_stats[crate::stats::MAX_HEALTH] = 1e9;
        seed
    });
    rig.join(2);
    (rig, alice)
}

/// A mob that outlives anything here.
fn tough() -> MobSeed {
    MobSeed::new("testmob", Data::builtin(), 1e9)
}

// the ramp

/// An enemy whose stacks changed, and how many it has now.
type Ramped = (EntityId, u32);

/// Alice throws an energy sword from `x` along +x at `ms`; the hits and the ramp changes by the
/// time it is through.
fn sword(rig: &mut Rig, alice: EntityId, x: f32, ms: u64) -> (Vec<(EntityId, i64)>, Vec<Ramped>) {
    rig.place(1, x, 0.5);
    let way = ([x, GROUND + 1.0, 0.5], [1.0, 0.0, 0.0]);
    let mut events = rig.outside(ms, |instance, now| {
        instance.fire(shot(alice, BLADE, 1, way, now), now)
    });
    for later in 1..=9 {
        events.extend(rig.tick(ms + later * 100));
    }
    let ramps = to(&events, 1).into_iter().filter_map(|event| match event {
        WorldEvent::RampChanged { enemy, stacks, .. } => Some((*enemy, *stacks)),
        _ => None,
    });
    (hurt(&events), ramps.collect())
}

/// Every energy sword puts a stack on the first enemy it meets and on none behind it, and each
/// stack raises what that enemy takes from the next hit on, up to the most.
#[test]
fn swords_stack_on_the_first_enemy() {
    let (mut rig, alice) = ninja();
    let [near, far] = [3.5, 9.5].map(|x| rig.mob_at(rooted(), x, 0.5));
    let most = numbers().ramp.most;
    for sword_no in 0..most + 2 {
        let held = sword_no.min(most);
        let (hits, ramps) = sword(&mut rig, alice, 0.5, u64::from(sword_no) * 1_000);
        let raised = 100 + 10 * i64::from(held);
        assert_eq!(hits, [(near, raised), (far, 100)], "sword {sword_no}");
        assert_eq!(ramps, [(near, (held + 1).min(most))]);
    }
}

/// A mob that stands still.
fn rooted() -> MobSeed {
    let mut seed = tough();
    seed.prefab = Some(Arc::new(Prefab {
        tags: vec![NO_AGGRO.into()],
        ..Prefab::default()
    }));
    seed
}

/// Another first enemy ends the stacks of the one before and begins with one; without a new one
/// they lapse; and they raise what Alice does alone, whatever it is.
#[test]
fn stacks_end_with_another_enemy_or_with_time() {
    let (mut rig, alice) = ninja();
    let [near, far] = [3.5, 9.5].map(|x| rig.mob_at(rooted(), x, 0.5));
    sword(&mut rig, alice, 0.5, 0);
    sword(&mut rig, alice, 0.5, 1_000);
    // From between them the far one is the first.
    let (hits, ramps) = sword(&mut rig, alice, 6.5, 2_000);
    assert_eq!((hits, ramps), (vec![(far, 100)], vec![(near, 0), (far, 1)]));
    let bob = rig.registry.player(SessionId(2)).unwrap().entity;
    let blow = |rig: &mut Rig, by: EntityId, ms: u64| {
        let events = rig.outside(ms, |instance, now| {
            let (sim, blocks) = instance.sim_and_blocks();
            let targets: Vec<Target> = (sim.targets(by, now).into_iter())
                .filter(|target| target.entity == far)
                .collect();
            sim.hit_targets(&blocks, (by, by, None), (&targets, &hit(100, "")), now, 0)
        });
        hurt(&events)[0].1
    };
    assert_eq!(
        (blow(&mut rig, alice, 3_000), blow(&mut rig, bob, 3_000)),
        (110, 100)
    );
    // It came within the 40 ms after 2 s; it lasts 4 s.
    let ends = |events: &[Outgoing]| {
        let over = |event: &&WorldEvent| matches!(event, WorldEvent::RampChanged { stacks: 0, .. });
        to(events, 1).into_iter().filter(over).count()
    };
    assert_eq!(
        (ends(&rig.tick(5_950)), blow(&mut rig, alice, 5_950)),
        (0, 110)
    );
    assert_eq!(
        (ends(&rig.tick(6_300)), blow(&mut rig, alice, 6_300)),
        (1, 100)
    );
}
