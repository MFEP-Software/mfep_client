import java.io.BufferedReader;
import java.io.InputStreamReader;

class simple_java {
    public static void main(String[] args) throws Exception {
        var input = new BufferedReader(new InputStreamReader(System.in));
        while (input.readLine() != null) {
            System.out.println("{\"status\":\"ready\",\"module\":\"simple_java\"}");
        }
    }
}
