import com.alibaba.fastjson2.JSONB;
import java.util.*;

public class JsonbBench {
    public static class User {
        public long id;
        public String name;
        public byte age;
        public short score;
        public char grade;
        public boolean active;
        public double balance;
        public float rating;

        public User() {}
        public User(long id, String name, byte age, short score, char grade, boolean active, double balance, float rating) {
            this.id = id;
            this.name = name;
            this.age = age;
            this.score = score;
            this.grade = grade;
            this.active = active;
            this.balance = balance;
            this.rating = rating;
        }
    }

    public static class Item {
        public String sku;
        public int qty;
        public double price;

        public Item() {}
        public Item(String sku, int qty, double price) {
            this.sku = sku;
            this.qty = qty;
            this.price = price;
        }
    }

    public static class Order {
        public String orderNo;
        public User buyer;
        public List<Item> items;
        public double total;
        public long createdAt;

        public Order() {}
    }

    static User makeUserAscii() {
        return new User(1234567890123L, "alice_smith", (byte) 28, (short) 950, 'A', true, 1234.56, 4.75f);
    }

    static User makeUserZh() {
        return new User(1234567890123L, "张三丰测试用户", (byte) 28, (short) 950, '中', true, 1234.56, 4.75f);
    }

    static List<User> makeUserList(int n) {
        List<User> list = new ArrayList<>(n);
        for (int i = 0; i < n; i++) {
            list.add(new User(10000L + i, "user_" + i, (byte) (20 + (i % 50)), (short) (500 + i), 'A', (i & 1) == 0, 100.5 + i, 4.5f));
        }
        return list;
    }

    static Order makeOrder() {
        Order o = new Order();
        o.orderNo = "ORD-2026-12-29-0001";
        o.buyer = makeUserZh();
        o.items = new ArrayList<>(10);
        for (int i = 0; i < 10; i++) {
            o.items.add(new Item("SKU-ITEM-00" + i, i + 1, 19.99 + i));
        }
        o.total = 1234.56;
        o.createdAt = 1700000000123L;
        return o;
    }

    interface Task {
        long run();
    }

    static volatile long BLACKHOLE = 0;

    static void bench(boolean csv, String key, int warmup, int iters, int sizeBytes, Task task) {
        long sink = 0;
        for (int i = 0; i < warmup; i++) {
            sink += task.run();
        }
        long t0 = System.nanoTime();
        for (int i = 0; i < iters; i++) {
            sink += task.run();
        }
        long elapsed = System.nanoTime() - t0;
        BLACKHOLE ^= sink;
        double nsPerOp = (double) elapsed / iters;
        double opsPerSec = 1e9 / nsPerOp;
        if (csv) {
            System.out.printf("%s,%.2f,%.0f,%d%n", key, nsPerOp, opsPerSec, sizeBytes);
        } else {
            System.out.printf("%-30s %10.1f ns/op  %12.0f ops/s  (%d B)%n", key, nsPerOp, opsPerSec, sizeBytes);
        }
    }

    public static void main(String[] args) {
        boolean csv = Arrays.asList(args).contains("--csv");

        User uAscii = makeUserAscii();
        User uZh = makeUserZh();
        List<User> uList = makeUserList(100);
        Order order = makeOrder();

        byte[] bUserAscii = JSONB.toBytes(uAscii);
        byte[] bUserZh = JSONB.toBytes(uZh);
        byte[] bUserList = JSONB.toBytes(uList);
        byte[] bOrder = JSONB.toBytes(order);

        bench(csv, "ser_user_ascii", 100_000, 1_000_000, bUserAscii.length, () -> JSONB.toBytes(uAscii).length);
        bench(csv, "de_user_ascii", 100_000, 1_000_000, bUserAscii.length, () -> JSONB.parseObject(bUserAscii, User.class).id);

        bench(csv, "ser_user_zh", 100_000, 1_000_000, bUserZh.length, () -> JSONB.toBytes(uZh).length);
        bench(csv, "de_user_zh", 100_000, 1_000_000, bUserZh.length, () -> JSONB.parseObject(bUserZh, User.class).id);

        bench(csv, "ser_list100", 2_000, 20_000, bUserList.length, () -> JSONB.toBytes(uList).length);
        bench(csv, "de_list100", 2_000, 20_000, bUserList.length, () -> JSONB.parseArray(bUserList, User.class).size());

        bench(csv, "ser_order_nested", 20_000, 200_000, bOrder.length, () -> JSONB.toBytes(order).length);
        bench(csv, "de_order_nested", 20_000, 200_000, bOrder.length, () -> JSONB.parseObject(bOrder, Order.class).items.size());
    }
}
