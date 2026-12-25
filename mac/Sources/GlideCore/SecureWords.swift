import Foundation

/// The two words of a PC in the lock frame (docs/PROTOCOL.md §10.5). A program on the PC can draw the frame in the ordinary
/// picture as well, but not the words: this Mac chose them at the set-up, and neither sends nor logs them.
public enum SecureWords {
    public static func pick() -> String {
        // The system's own source of random numbers, which nobody can guess.
        let first = Int.random(in: 0 ..< all.count), second = (first + Int.random(in: 1 ..< all.count)) % all.count
        return "\(all[first]) \(all[second])"
    }

    /// Things that everybody knows, easy to tell apart, and none that offends somebody.
    public static let all = """
        acorn album almond amber anchor apple apron arrow autumn badge bagel balcony bamboo banana barn basil basket
        beach beacon beaver bench berry bicycle birch biscuit blanket blossom bonfire bottle branch bread breeze
        bridge broom bubble bucket butter button cabin cactus camel candle canoe canyon caramel carrot castle cedar
        cello chalk cherry chimney cinnamon citrus clover coast cobalt cocoa compass copper coral cotton cradle crayon
        cricket crystal cupboard curtain cushion daisy desert dolphin donkey drawer drum eagle echo ember engine
        fabric falcon feather fennel ferry fiddle fig flannel flute forest fossil fountain fox garden garlic garnet
        ginger giraffe glacier glove granite grape guitar hammer hammock harbor harvest hazel hedge helmet heron hill
        honey horizon igloo island ivory ivy jacket jasmine jelly jigsaw juniper kettle kitchen kite koala ladder
        lagoon lantern laundry lavender lemon lentil library lilac linen lobster locket lotus magnet mango maple
        marble marigold market meadow melon mirror mitten moss mountain mushroom mustard napkin nectar needle nest
        noodle nutmeg oak oasis oatmeal ocean olive onion opal orange orchard orchid otter oven oyster paddle palace
        panda parade parrot pasta peach peanut pebble pelican pencil penguin pepper piano picnic pillow pine planet
        plum pocket pond poppy potato prairie puddle pumpkin puzzle quartz quilt rabbit raccoon radish raft rainbow
        raisin raven ribbon river robin rocket saddle saffron sail salmon sandal saucer scarf seashell shovel silver
        sketch sparrow spinach spoon squirrel stable stream suitcase sunset swan teapot thimble ticket tiger timber
        toast tomato tractor trumpet tulip tunnel turtle umbrella valley vanilla velvet violin waffle wagon walnut
        whale willow winter zebra
        """.split { $0 == " " || $0 == "\n" }.map(String.init)
}
