-- 挑衅的额外仇恨由世界服按施放者属性和坦姿结算。

function doAction(player, in_combo)
    effects = EffectsBuilder()
    effects:provoke()

    return effects
end
