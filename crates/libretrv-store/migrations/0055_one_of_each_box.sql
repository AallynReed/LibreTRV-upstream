-- Schema version 55: one Chaos Chest, golden one and Greater Dragon Cache. The install has each twice, alike in all but
-- the path, and the two didn't stack; players are given the second alone now (data/trading.yaml `given_as`), and what they
-- hold goes with it.

UPDATE items SET prefab = 'item/lootbox/chaoschest_notrade' WHERE lower(prefab) = 'item/lootbox/chaoschest';
UPDATE items SET prefab = 'item/lootbox/chaoschest_gold_notrade' WHERE lower(prefab) = 'item/lootbox/chaoschest_gold';
UPDATE chest_items SET prefab = 'item/lootbox/chaoschest_notrade' WHERE lower(prefab) = 'item/lootbox/chaoschest';
UPDATE chest_items SET prefab = 'item/lootbox/chaoschest_gold_notrade' WHERE lower(prefab) = 'item/lootbox/chaoschest_gold';
UPDATE club_chest_items SET prefab = 'item/lootbox/chaoschest_notrade' WHERE lower(prefab) = 'item/lootbox/chaoschest';
UPDATE club_chest_items SET prefab = 'item/lootbox/chaoschest_gold_notrade'
    WHERE lower(prefab) = 'item/lootbox/chaoschest_gold';
UPDATE market_listings SET prefab = 'item/lootbox/chaoschest_notrade' WHERE lower(prefab) = 'item/lootbox/chaoschest';
UPDATE market_listings SET prefab = 'item/lootbox/chaoschest_gold_notrade'
    WHERE lower(prefab) = 'item/lootbox/chaoschest_gold';
UPDATE items SET prefab = 'item/lootbox/dragon/generic_greater_notrade'
    WHERE lower(prefab) = 'item/lootbox/dragon/generic_greater';
UPDATE chest_items SET prefab = 'item/lootbox/dragon/generic_greater_notrade'
    WHERE lower(prefab) = 'item/lootbox/dragon/generic_greater';
UPDATE club_chest_items SET prefab = 'item/lootbox/dragon/generic_greater_notrade'
    WHERE lower(prefab) = 'item/lootbox/dragon/generic_greater';
UPDATE market_listings SET prefab = 'item/lootbox/dragon/generic_greater_notrade'
    WHERE lower(prefab) = 'item/lootbox/dragon/generic_greater';
